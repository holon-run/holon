use super::*;
use std::fs::File;
use tempfile::tempdir;

#[test]
fn reads_visual_reference() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("image.png");
    let bytes = png_header_bytes(320, 240);
    fs::write(&path, &bytes).unwrap();

    let image = read_visual_reference(&path).unwrap();
    let reference = image.visual_reference;

    assert_eq!(reference.kind, "visual_reference");
    assert_eq!(reference.mime, "image/png");
    assert_eq!(reference.byte_count, bytes.len() as u64);
    assert_eq!(reference.size.width, Some(320));
    assert_eq!(reference.size.height, Some(240));
    assert_eq!(reference.sha256, format!("{:x}", Sha256::digest(&bytes)));
    assert!(reference.id.starts_with("vis_"));
    assert_eq!(image.bytes, bytes);
}

#[tokio::test]
async fn classifies_provider_failure_during_correction_retry() {
    let mut call_count = 0;

    let error = generate_and_parse_view_image_observation(
        "Describe the image.",
        &test_visual_reference(),
        &test_vision_selection(),
        |_request_prompt| {
            call_count += 1;
            let response = if call_count == 1 {
                Ok("not valid visual observation".to_string())
            } else {
                Err(anyhow!("provider unavailable on retry"))
            };
            async move { response }
        },
    )
    .await
    .unwrap_err();

    assert_eq!(call_count, 2);
    let ViewImageObservationGenerationError::Provider {
        initial_validation_error,
        initial_response_preview,
        error,
    } = error
    else {
        panic!("expected the correction retry provider failure to be classified as provider error");
    };
    assert_eq!(
        initial_validation_error
            .expect("initial response should fail validation")
            .to_string(),
        "vision adapter response did not contain JSON"
    );
    assert_eq!(
        initial_response_preview.as_deref(),
        Some("not valid visual observation")
    );
    assert_eq!(error.to_string(), "provider unavailable on retry");

    let tool_error =
        crate::tool::tool_error_from_anyhow(&vision_observation_failed_after_validation_retry(
            &test_vision_selection(),
            &anyhow!("initial response was invalid"),
            "not valid visual observation",
            anyhow!("provider unavailable on retry"),
            None,
        ));
    assert_eq!(tool_error.kind, "vision_observation_failed");
    assert_eq!(
        tool_error.details.as_ref().unwrap()["failure_stage"],
        "provider_generation"
    );
    assert_eq!(
        tool_error.details.as_ref().unwrap()["initial_validation_error"],
        "initial response was invalid"
    );
    assert_eq!(
        tool_error.details.as_ref().unwrap()["initial_response_preview"],
        "not valid visual observation"
    );
}

#[test]
fn observation_cache_key_contract() {
    let reference = test_visual_reference();
    let make_key = |route, config| observation_cache_key(&reference, "Inspect", route, config);
    let route = "openai@default/vision-a";
    let key = make_key(route, "config-a");
    assert_eq!(
        key.visual_reference_id, reference.id,
        "case=visual_reference"
    );
    assert_eq!(key.prompt, "Inspect", "case=prompt");
    assert_eq!(
        key.observation_schema, "visual_observation.v1",
        "case=schema"
    );
    assert_eq!(
        key.generation_policy, "openai-compatible-image-input.v1",
        "case=generation_policy"
    );
    assert_eq!(key, make_key(route, "config-a"), "case=identical_inputs");
    for (case, route, config) in [
        ("endpoint", "openai@other/vision-a", "config-a"),
        ("model", "openai@default/vision-b", "config-a"),
        ("config", route, "config-b"),
    ] {
        assert_ne!(key, make_key(route, config), "case={case}");
    }
    let mut older = key.clone();
    older.contract_version = "view_image.v1".to_string();
    assert_ne!(key, older, "case=contract_version");
}

#[test]
fn view_image_provider_failures_preserve_failure_classification() {
    use crate::provider::{
        provider_transport_error_with_code, ProviderFailureClassification, ProviderFailureKind,
        RetryDisposition,
    };
    for (kind, expected, disposition) in [
        (
            ProviderFailureKind::RateLimited,
            "rate_limited",
            RetryDisposition::Retryable,
        ),
        (
            ProviderFailureKind::Connection,
            "connection",
            RetryDisposition::Retryable,
        ),
        (
            ProviderFailureKind::AuthError,
            "auth_error",
            RetryDisposition::FailFast,
        ),
        (
            ProviderFailureKind::ContractError,
            "contract_error",
            RetryDisposition::FailFast,
        ),
    ] {
        for correction_retry in [false, true] {
            let error = provider_transport_error_with_code(
                    ProviderFailureClassification { kind, disposition },
                    None, None, None, "provider rejected observation at https://private-endpoint.example/api?token=secret",
                );
            let error = if correction_retry {
                vision_observation_failed_after_validation_retry(
                    &test_vision_selection(),
                    &anyhow!("invalid JSON"),
                    "invalid response",
                    error,
                    None,
                )
            } else {
                vision_observation_failed(&test_vision_selection(), error, None)
            };
            let error = crate::tool::tool_error_from_anyhow(&error);
            assert!(!error.render().contains("private-endpoint"));
            assert!(!error.render().contains("token=secret"));
            assert_eq!(error.retryable, disposition == RetryDisposition::Retryable);
            let details = error.details.unwrap();
            assert_eq!(details["provider_failure"]["kind"], expected);
            assert_eq!(
                details["selection"]["resolved_model"],
                "openai@default/gpt-5.4"
            );
        }
    }
}

#[test]
fn rejects_invalid_visual_reference_inputs() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("not-image.txt"), b"hello").unwrap();
    File::create(dir.path().join("large.png"))
        .unwrap()
        .set_len(MAX_IMAGE_BYTES + 1)
        .unwrap();
    fs::write(
        dir.path().join("huge.png"),
        png_header_bytes(100_000, 100_000),
    )
    .unwrap();

    for (case, filename, expected) in [
        ("missing_file", "missing.png", "readable local image file"),
        ("non_image", "not-image.txt", "supported image file"),
        ("file_size", "large.png", "file size"),
        ("pixel_count", "huge.png", "pixel count"),
    ] {
        let err = read_visual_reference(&dir.path().join(filename))
            .expect_err(&format!("case={case}: expected rejection"));
        let error = crate::tool::tool_error_from_anyhow(&err);
        assert_eq!(error.kind, "invalid_tool_input", "case={case}");
        assert!(
            error.message.contains(expected),
            "case={case}: expected {expected:?} in {:?}",
            error.message
        );
    }
}

fn png_header_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes
}

fn test_visual_reference() -> ViewImageVisualReference {
    ViewImageVisualReference {
        kind: "visual_reference".to_string(),
        id: "vis_test".to_string(),
        path: Path::new("image.png").to_path_buf(),
        workspace_uri: None,
        sha256: "sha256".to_string(),
        mime: "image/png".to_string(),
        byte_count: 10,
        size: ViewImageReferenceSize {
            width: Some(1),
            height: Some(1),
        },
        created_at: Utc::now(),
    }
}

#[test]
fn provider_failure_payload_is_bounded_redacted_and_keeps_the_selected_candidate() {
    let mut selection = test_vision_selection();
    selection.candidates = (0..1020)
        .map(|index| crate::types::ViewImageVisionCandidate {
            provider: "openai".into(),
            model: format!("vision-{index}"),
            model_ref: format!("openai@default/vision-{index}"),
            image_input: true,
            reason: "model_advertises_image_input".into(),
        })
        .collect();
    selection.resolved_model = Some("openai@default/vision-1019".into());
    let raw = format!(
            "invalid_request_error Thinking mode does not support this tool_choice https://private-endpoint.example/?token=secret Authorization: Bearer secret-token api_key=secret-key sk-bare-secret {}",
            "长".repeat(1000),
        );
    for correction_retry in [false, true] {
        let error = if correction_retry {
            vision_observation_failed_after_validation_retry(
                &selection,
                &anyhow!("invalid JSON"),
                "invalid response",
                anyhow!(raw.clone()),
                None,
            )
        } else {
            vision_observation_failed(&selection, anyhow!(raw.clone()), None)
        };
        let error = crate::tool::tool_error_from_anyhow(&error);
        let rendered = error.render();
        for secret in [
            "private-endpoint",
            "token=secret",
            "secret-token",
            "secret-key",
            "sk-bare-secret",
        ] {
            assert!(!rendered.contains(secret), "must redact {secret}");
        }
        let details = error.details.unwrap();
        let candidates = details["selection"]["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 10);
        assert_eq!(details["selection"]["candidates_total"], 1020);
        assert_eq!(details["selection"]["candidates_truncated"], true);
        assert_eq!(
            candidates[9]["model_ref"],
            selection.resolved_model.as_deref().unwrap()
        );
        let summary = details["provider_error"].as_str().unwrap();
        assert!(summary.contains("Thinking mode does not support this tool_choice"));
        assert!(summary.chars().count() <= 500);
        assert!(rendered.len() < 10_000);
    }
    selection.candidates.clear();
    assert_eq!(
        compact_vision_selection(&selection)["candidates_truncated"],
        false
    );
}

fn test_vision_selection() -> ViewImageVisionSelection {
    ViewImageVisionSelection {
        requested_model: None,
        resolved_model: Some("openai@default/gpt-5.4".to_string()),
        selection_source: Some("automatic".to_string()),
        contract_version: Some(crate::config::VIEW_IMAGE_CONTRACT_VERSION.to_string()),
        selected_mode: ViewImageSelectedMode::VisionAdapter,
        vision_provider: Some("openai".to_string()),
        vision_model: Some("gpt-5.4".to_string()),
        selection_reason: "test".to_string(),
        primary_provider: Some("openai".to_string()),
        primary_model: Some("gpt-5.4".to_string()),
        candidates: Vec::new(),
    }
}
