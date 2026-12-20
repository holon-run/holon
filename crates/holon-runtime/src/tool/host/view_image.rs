use super::serialize_success;
use crate::runtime::RuntimeHandle;
use crate::runtime::ViewImageObservationCacheKey;
use crate::system::ExecutionScopeKind;
use crate::tool::helpers::invalid_tool_input;
use crate::tool::helpers::parse_tool_args;
use crate::tool::helpers::validate_non_empty;
use crate::tool::ToolError;
use crate::types::AuthorityClass;
use crate::types::ViewImageReferenceSize;
use crate::types::ViewImageResult;
use crate::types::ViewImageSelectedMode;
use crate::types::ViewImageVisionSelection;
use crate::types::ViewImageVisualReference;
use anyhow::anyhow;
use anyhow::Result;
use chrono::Utc;
pub(crate) use holon_provider::provider::image_delivery::MAX_VIEW_IMAGE_BYTES as MAX_IMAGE_BYTES;
use serde_json::json;
use serde_json::Value;
use sha2::Digest;
use sha2::Sha256;
use std::fs;
use std::fs::File;
use std::io::Read;
use std::path::Path;

pub(crate) use holon_tools::builtins::view_image::*;

pub(crate) async fn execute(
    runtime: &RuntimeHandle,
    _agent_id: &str,
    _authority_class: &AuthorityClass,
    input: &Value,
) -> Result<crate::tool::ToolResult> {
    let args: ViewImageArgs = parse_tool_args(NAME, input)?;
    let path = validate_non_empty(args.path, NAME, "path")?;
    let prompt = validate_non_empty(args.prompt, NAME, "prompt")?;
    let execution = runtime
        .effective_execution(ExecutionScopeKind::AgentTurn)
        .await?;
    let resolved_path = execution.workspace.resolve_read_path(&path)?;
    let image = read_visual_reference(&resolved_path)?;
    let mut visual_reference = image.visual_reference;
    visual_reference.workspace_uri = Some(resolved_path.to_string_lossy().into_owned());
    let prepared = runtime
        .prepare_view_image_observation(args.model.as_deref())
        .await?;
    let resolved_selection = prepared.route_selection.clone();
    let vision_selection = resolved_selection.selection.clone();
    if vision_selection.selected_mode == ViewImageSelectedMode::Unavailable {
        return Err(vision_adapter_unavailable(vision_selection));
    }
    let cache_key = observation_cache_key(
        &visual_reference,
        &prompt,
        vision_selection
            .resolved_model
            .as_deref()
            .ok_or_else(|| anyhow!("ViewImage selection missing canonical route"))?,
        &prepared.endpoint_config_identity,
    );
    if let Some(observation) = runtime.cached_view_image_observation(&cache_key).await {
        let selected_mode = vision_selection.selected_mode.clone();
        return serialize_success(
            NAME,
            &ViewImageResult {
                cache_hit: true,
                visual_reference,
                observation,
                selected_mode,
                vision_selection,
                summary_text: Some("ViewImage reused cached visual observation".to_string()),
            },
        );
    }
    let generation_runtime = runtime.clone();
    let generation_selection = prepared;
    let generation_media_type = visual_reference.mime.clone();
    let generation_bytes = image.bytes;
    let generation_result = generate_and_parse_view_image_observation(
        &prompt,
        &visual_reference,
        &vision_selection,
        move |request_prompt| {
            let runtime = generation_runtime.clone();
            let selection = generation_selection.clone();
            let media_type = generation_media_type.clone();
            let bytes = generation_bytes.clone();
            async move {
                runtime
                    .generate_view_image_observation(
                        &selection,
                        &request_prompt,
                        &media_type,
                        &bytes,
                    )
                    .await
            }
        },
    )
    .await;
    let observation = match generation_result {
        Ok(observation) => {
            runtime
                .record_view_image_candidate_success(&resolved_selection)
                .await;
            observation
        }
        Err(ViewImageObservationGenerationError::Provider {
            initial_validation_error: None,
            error,
            ..
        }) => {
            let health = runtime
                .record_view_image_candidate_provider_failure(&resolved_selection, &error)
                .await;
            return Err(vision_observation_failed(&vision_selection, error, health));
        }
        Err(ViewImageObservationGenerationError::Provider {
            initial_validation_error: Some(first_validation_error),
            initial_response_preview,
            error,
        }) => {
            let health = runtime
                .record_view_image_candidate_provider_failure(&resolved_selection, &error)
                .await;
            return Err(vision_observation_failed_after_validation_retry(
                &vision_selection,
                &first_validation_error,
                initial_response_preview.as_deref().unwrap_or(""),
                error,
                health,
            ));
        }
        Err(ViewImageObservationGenerationError::Validation {
            first_raw,
            second_raw,
            first_error,
            second_error,
        }) => {
            let candidate_health = runtime
                .record_view_image_candidate_protocol_failure(&resolved_selection)
                .await;
            return Err(vision_observation_validation_failed(
                &vision_selection,
                &first_raw,
                &second_raw,
                &first_error,
                second_error,
                resolved_selection
                    .selected_route
                    .as_ref()
                    .map(|route| route.as_string()),
                candidate_health,
            ));
        }
    };
    runtime
        .cache_view_image_observation(cache_key, observation.clone())
        .await;
    let summary_text = Some(format!(
        "ViewImage generated a visual observation with {}/{} for {}",
        vision_selection
            .vision_provider
            .as_deref()
            .unwrap_or("unknown-provider"),
        vision_selection
            .vision_model
            .as_deref()
            .unwrap_or("unknown-model"),
        visual_reference.mime
    ));
    serialize_success(
        NAME,
        &ViewImageResult {
            cache_hit: false,
            visual_reference,
            observation,
            selected_mode: vision_selection.selected_mode.clone(),
            vision_selection,
            summary_text,
        },
    )
}

fn vision_provider_failure_details(
    selection: &ViewImageVisionSelection,
    error: &anyhow::Error,
    health: Option<crate::runtime::ViewImageCandidateFailureStatus>,
) -> Value {
    json!({
        "selection": compact_vision_selection(selection),
        "provider_failure": crate::provider::classify_provider_error(error),
        "provider_error_code": crate::provider::provider_error_code(error),
        "provider_error": crate::provider::sanitized_provider_error(error),
        "failure_stage": "provider_generation",
        "selected_mode": selection.selected_mode,
        "selection_reason": selection.selection_reason,
        "vision_provider": selection.vision_provider,
        "vision_model": selection.vision_model,
        "candidate_health": {
            "model_ref": selection.resolved_model,
            "consecutive_protocol_failures": health.map(|status| status.consecutive_protocol_failures),
            "failure_threshold": crate::runtime::VIEW_IMAGE_PROTOCOL_FAILURE_THRESHOLD,
            "circuit_open": health.is_some_and(|status| status.circuit_open),
            "cooldown_seconds": health.map_or(0, |status| status.cooldown_seconds),
        },
    })
}

fn vision_observation_failed(
    selection: &ViewImageVisionSelection,
    error: anyhow::Error,
    health: Option<crate::runtime::ViewImageCandidateFailureStatus>,
) -> anyhow::Error {
    let failure = crate::provider::classify_provider_error(&error);
    ToolError::new(
        "vision_observation_failed",
        "ViewImage provider could not generate a visual observation",
    )
    .with_retryable(failure.disposition == crate::provider::RetryDisposition::Retryable)
    .with_details(vision_provider_failure_details(selection, &error, health))
    .with_recovery_hint("configure an OpenAI-compatible vision model with valid credentials, or retry after provider failures are resolved")
    .into()
}

fn vision_observation_failed_after_validation_retry(
    selection: &ViewImageVisionSelection,
    first_validation_error: &anyhow::Error,
    initial_response_preview: &str,
    error: anyhow::Error,
    health: Option<crate::runtime::ViewImageCandidateFailureStatus>,
) -> anyhow::Error {
    let failure = crate::provider::classify_provider_error(&error);
    let mut details = vision_provider_failure_details(selection, &error, health);
    details["initial_validation_error"] = json!(first_validation_error.to_string());
    details["initial_response_preview"] = json!(bounded_response_preview(initial_response_preview));
    ToolError::new(
        "vision_observation_failed",
        "ViewImage provider failed after a response correction retry",
    )
    .with_retryable(failure.disposition == crate::provider::RetryDisposition::Retryable)
    .with_details(details)
    .with_recovery_hint(
        "check the configured vision provider or model credentials and retry after provider failures are resolved",
    )
    .into()
}

fn vision_observation_validation_failed(
    selection: &ViewImageVisionSelection,
    first_raw: &str,
    second_raw: &str,
    first_error: &anyhow::Error,
    second_error: anyhow::Error,
    candidate_model_ref: Option<String>,
    candidate_health: Option<crate::runtime::ViewImageCandidateFailureStatus>,
) -> anyhow::Error {
    ToolError::new(
        "vision_observation_failed",
        format!(
            "ViewImage received invalid visual observations after one correction retry: {second_error}"
        ),
    )
    .with_details(json!({
        "failure_stage": "response_validation",
        "selected_mode": selection.selected_mode,
        "selection_reason": selection.selection_reason,
        "vision_provider": selection.vision_provider,
        "vision_model": selection.vision_model,
        "retry_attempted": true,
        "initial_validation_error": first_error.to_string(),
        "final_validation_error": second_error.to_string(),
        "initial_response_preview": bounded_response_preview(first_raw),
        "final_response_preview": bounded_response_preview(second_raw),
        "candidate_health": {
            "model_ref": candidate_model_ref,
            "consecutive_protocol_failures": candidate_health.map(|health| health.consecutive_protocol_failures),
            "failure_threshold": crate::runtime::VIEW_IMAGE_PROTOCOL_FAILURE_THRESHOLD,
            "circuit_open": candidate_health.is_some_and(|health| health.circuit_open),
            "cooldown_seconds": candidate_health.map_or(0, |health| health.cooldown_seconds),
        },
    }))
    .with_recovery_hint(
        "the vision endpoint returned an incompatible response twice; inspect the selected model's JSON compatibility or configure another vision model",
    )
    .into()
}

fn observation_cache_key(
    visual_reference: &ViewImageVisualReference,
    prompt: &str,
    canonical_route: &str,
    endpoint_config_identity: &str,
) -> ViewImageObservationCacheKey {
    ViewImageObservationCacheKey {
        canonical_route: canonical_route.to_string(),
        endpoint_config_identity: endpoint_config_identity.to_string(),
        contract_version: crate::config::VIEW_IMAGE_CONTRACT_VERSION.to_string(),
        visual_reference_id: visual_reference.id.clone(),
        prompt: prompt.to_string(),
        observation_schema: VISUAL_OBSERVATION_SCHEMA.to_string(),
        generation_policy: VIEW_IMAGE_OBSERVATION_GENERATION_POLICY.to_string(),
    }
}

pub(crate) fn read_visual_reference(path: &Path) -> Result<ReadImage> {
    let file_metadata = fs::metadata(path).map_err(|error| {
        invalid_tool_input(
            NAME,
            "ViewImage `path` must refer to a readable local image file",
            json!({
                "field": "path",
                "path": path,
                "io_error": error.to_string(),
            }),
            "provide a readable PNG, JPEG, GIF, or WebP image file path",
        )
    })?;
    if !file_metadata.is_file() {
        return Err(invalid_tool_input(
            NAME,
            "ViewImage `path` must refer to a regular file",
            json!({
                "field": "path",
                "path": path,
                "validation_error": "not a regular file",
            }),
            "provide a path to a readable PNG, JPEG, GIF, or WebP image file",
        ));
    }
    let byte_count = file_metadata.len();
    if byte_count > MAX_IMAGE_BYTES {
        return Err(invalid_tool_input(
            NAME,
            "ViewImage `path` exceeds the maximum supported image file size",
            json!({
                "field": "path",
                "path": path,
                "byte_count": byte_count,
                "max_byte_count": MAX_IMAGE_BYTES,
            }),
            "provide a smaller local image file",
        ));
    }
    let mut file = File::open(path).map_err(|error| {
        ToolError::new(
            "image_read_failed",
            format!("failed to read image file: {error}"),
        )
        .with_details(json!({
            "path": path,
            "io_error": error.to_string(),
        }))
        .with_recovery_hint("provide a readable local image file path")
    })?;
    let mut bytes = Vec::new();
    let mut reader = file.by_ref().take(MAX_IMAGE_BYTES + 1);
    reader.read_to_end(&mut bytes).map_err(|error| {
        ToolError::new(
            "image_read_failed",
            format!("failed to read image file: {error}"),
        )
        .with_details(json!({
            "path": path,
            "io_error": error.to_string(),
        }))
        .with_recovery_hint("provide a readable local image file path")
    })?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(invalid_tool_input(
            NAME,
            "ViewImage `path` exceeds the maximum supported image file size",
            json!({
                "field": "path",
                "path": path,
                "byte_count": bytes.len(),
                "max_byte_count": MAX_IMAGE_BYTES,
            }),
            "provide a smaller local image file",
        ));
    }
    let Some(header) = ImageHeader::parse(&bytes) else {
        return Err(invalid_tool_input(
            NAME,
            "ViewImage `path` must refer to a supported image file",
            json!({
                "field": "path",
                "path": path,
                "validation_error": "unsupported image header",
                "supported_media_types": ["image/png", "image/jpeg", "image/gif", "image/webp"],
            }),
            "provide a PNG, JPEG, GIF, or WebP image file",
        ));
    };
    if let (Some(width), Some(height)) = (header.width, header.height) {
        let pixels = u64::from(width) * u64::from(height);
        if pixels > MAX_IMAGE_PIXELS {
            return Err(invalid_tool_input(
                NAME,
                "ViewImage `path` exceeds the maximum supported decoded pixel count",
                json!({
                    "field": "path",
                    "path": path,
                    "width": width,
                    "height": height,
                    "pixel_count": pixels,
                    "max_pixel_count": MAX_IMAGE_PIXELS,
                }),
                "provide an image with fewer decoded pixels",
            ));
        }
    }
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    let visual_reference = ViewImageVisualReference {
        kind: "visual_reference".to_string(),
        id: format!("vis_{}", &sha256[..16]),
        path: path.to_path_buf(),
        workspace_uri: None,
        sha256,
        mime: header.media_type.to_string(),
        byte_count: bytes.len() as u64,
        size: ViewImageReferenceSize {
            width: header.width,
            height: header.height,
        },
        created_at: Utc::now(),
    };
    Ok(ReadImage {
        visual_reference,
        bytes,
    })
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
