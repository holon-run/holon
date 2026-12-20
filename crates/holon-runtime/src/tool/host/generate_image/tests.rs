use super::*;

#[test]
fn generate_image_original_survives_failed_local_delivery_without_overwrite() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("retained.source.bin");
    let bytes = b"unknown or damaged provider output";
    write_generated_file(&original, bytes).unwrap();
    let failure = deliver_image(bytes, "png").unwrap_err();
    assert_eq!(failure.code, "unsupported_source_image_format");
    assert_eq!(fs::read(&original).unwrap(), bytes);
    assert!(write_generated_file(&original, b"must not replace").is_err());
    assert_eq!(fs::read(&original).unwrap(), bytes);
}

#[test]
fn generate_image_preserves_structured_preflight_errors() {
    let error: anyhow::Error =
        ToolError::new("unsupported_image_parameter", "unsupported background").into();
    let error = generate_image_failed(error);
    assert_eq!(
        error.downcast_ref::<ToolError>().unwrap().kind,
        "unsupported_image_parameter"
    );
}
