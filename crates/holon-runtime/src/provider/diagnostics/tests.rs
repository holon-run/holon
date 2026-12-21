use super::*;
use crate::provider::tests::support::test_config;

#[test]
fn provider_doctor_includes_onboarding_report_contract() {
    let fixture = test_config("openai/gpt-5.4", &[], Some("openai-key"), None, false);
    let doctor = provider_doctor(&fixture.config);

    assert_eq!(doctor["onboarding"]["schema_version"].as_u64(), Some(1));
    assert_eq!(doctor["onboarding"]["status"].as_str(), Some("configured"));
    assert_eq!(doctor["search"]["status"].as_str(), Some("configured"));
    assert!(doctor["onboarding"]["sections"]
        .as_array()
        .expect("onboarding sections")
        .iter()
        .any(|section| section["id"].as_str() == Some("model_provider")));
}
