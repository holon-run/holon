use serde_json::json;

use crate::tool::helpers::parse_tool_args;

use super::{reject_legacy_agent_creation_input, CreateAgentArgs, NAME};

#[test]
fn create_agent_description_maps_agy_to_the_antigravity_harness_profile() {
    let description = super::definition().unwrap().spec.description;
    assert!(description.contains("`agy`"));
    assert!(description.contains("`antigravity` harness profile"));
    assert!(description.contains("`agy acp`"));
    assert!(description.contains("\"harness_profile\":\"antigravity\""));
    assert!(description.contains("the harness validates"));
    assert!(description.contains("fails the turn without"));
}

#[test]
fn create_agent_rejects_unknown_top_level_and_nested_fields() {
    for (case, payload, expected_fragment) in [
        (
            "caller_controlled_provenance",
            json!({
                "agent_id": "release-bot",
                "authority_class": "operator",
                "lineage_parent_agent_id": "root-agent"
            }),
            "unknown field",
        ),
        (
            "unknown_nested_model_field",
            json!({
                "agent_id": "release-bot",
                "model": {
                    "provider": "anthropic",
                    "model": "claude-haiku-4-5",
                    "max_output_token": 1000
                }
            }),
            "max_output_token",
        ),
    ] {
        let error = parse_tool_args::<CreateAgentArgs>(NAME, &payload).unwrap_err();
        assert!(
            error.to_string().contains(expected_fragment),
            "case={case}: unexpected error: {error}"
        );
    }
}

#[test]
fn create_agent_rejects_legacy_identity_fields_with_stable_error() {
    let error = reject_legacy_agent_creation_input(&json!({
        "agent_id": "release-bot",
        "profile_preset": "public_named"
    }))
    .expect_err("legacy identity fields should have a stable typed error");

    let tool_error = error
        .downcast_ref::<crate::tool::ToolError>()
        .expect("typed tool error");
    assert_eq!(tool_error.kind, "legacy_agent_creation_input");
}
