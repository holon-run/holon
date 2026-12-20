use super::CreateAgentRequest;
use serde_json::json;

#[test]
fn create_agent_request_preserves_driver_selection_and_legacy_omission() {
    let legacy: CreateAgentRequest = serde_json::from_value(json!({"template": "helper"})).unwrap();
    let encoded = serde_json::to_value(legacy).unwrap();
    assert!(encoded.get("execution_driver").is_none());
    assert!(encoded.get("acp_model").is_none());

    let driver = json!({"kind": "acp", "harness_profile": "custom", "role": "reviewer"});
    let request: CreateAgentRequest = serde_json::from_value(json!({
        "execution_driver": driver, "acp_model": "model-a"
    }))
    .unwrap();
    let encoded = serde_json::to_value(request).unwrap();
    assert_eq!(encoded["execution_driver"], driver);
    assert_eq!(encoded["acp_model"], "model-a");
}
