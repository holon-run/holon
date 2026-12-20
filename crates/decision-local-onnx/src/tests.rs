use super::*;

#[test]
fn validates_local_model_files_and_checksum() {
    let directory = tempfile::tempdir().expect("tempdir");
    let model = directory.path().join(DEFAULT_MODEL);
    let tokenizer = directory.path().join(DEFAULT_TOKENIZER);
    fs::write(&model, b"model").expect("model");
    fs::write(&tokenizer, b"{}").expect("tokenizer");
    // sha256("model"), hard-coded so this test no longer recomputes the
    // production `verify_sha256` formula.
    let config = LocalOnnxConfig {
        model_dir: directory.path().into(),
        variant: "q4f16".into(),
        num_threads: 1,
        checksum: Some("9372c470eeadd5ecd9c3c74c2b3cb633f8e2f2fad799250a0f70d652b6b825e4".into()),
    };
    let files = config.validate().expect("valid files");
    assert_eq!(files.model_path, model.canonicalize().expect("canonical"));
    // No manifest file: validate falls back to `ModelManifest::default()`
    // with the open-jev names (folded from the former
    // `manifest_is_optional_and_defaults_to_open_jev_names`).
    assert_eq!(
        files.tokenizer_path,
        tokenizer.canonicalize().expect("canonical")
    );
    assert_eq!(files.manifest.model, DEFAULT_MODEL);
    assert_eq!(files.manifest.input_ids, "input_ids");

    let mismatched = LocalOnnxConfig {
        checksum: Some("deadbeef".into()),
        ..config
    };
    assert!(matches!(
        mismatched.validate(),
        Err(LocalOnnxError::ChecksumMismatch { .. })
    ));
}

#[test]
fn rejects_zero_threads() {
    let config = LocalOnnxConfig {
        model_dir: PathBuf::from("models"),
        variant: "fp16".into(),
        num_threads: 0,
        checksum: None,
    };
    assert!(matches!(
        config.validate(),
        Err(LocalOnnxError::InvalidConfig(message)) if message.contains("num_threads")
    ));
}

#[test]
fn manifest_requires_explicit_encoding() {
    let error = serde_json::from_str::<ModelManifest>(r#"{"model": "model.onnx"}"#)
        .expect_err("missing encoding must fail");
    assert!(error.to_string().contains("encoding"));
}

#[test]
fn rejects_manifest_paths_outside_model_dir() {
    let directory = tempfile::tempdir().expect("tempdir");
    let model_dir = directory.path().join("models");
    fs::create_dir(&model_dir).expect("model dir");
    let outside = directory.path().join("outside.onnx");
    fs::write(&outside, b"model").expect("outside model");

    let escaped = resolve_model_file(&model_dir, "../outside.onnx", "model").expect_err("rejected");
    assert!(matches!(escaped, LocalOnnxError::InvalidManifest(_)));

    let absolute = resolve_model_file(&model_dir, &outside.display().to_string(), "model")
        .expect_err("absolute rejected");
    assert!(matches!(absolute, LocalOnnxError::InvalidManifest(_)));
}

#[cfg(not(feature = "onnx"))]
#[test]
fn contract_reports_feature_disabled_without_network_or_model_inference() {
    let directory = tempfile::tempdir().expect("tempdir");
    fs::write(directory.path().join(DEFAULT_MODEL), b"model").expect("model");
    fs::write(directory.path().join(DEFAULT_TOKENIZER), b"{}").expect("tokenizer");
    let provider = LocalOnnxProvider::new(LocalOnnxConfig {
        model_dir: directory.path().into(),
        variant: "q4f16".into(),
        num_threads: 1,
        checksum: None,
    })
    .expect("provider");
    let request = DecisionRequest {
        request_id: "req-local-onnx".into(),
        input: Value::String("hello".into()),
        candidates: vec![Value::String("world".into())],
        schema: "choose one".into(),
        schema_version: "1".into(),
        metadata: Default::default(),
        deadline_ms: None,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");
    let result = runtime.block_on(provider.decide(request, DecisionContext::new()));
    assert!(matches!(
        result,
        Err(DecisionError::Provider(message)) if message.contains("support is not enabled")
    ));
}

#[cfg(feature = "onnx")]
#[test]
fn softmax_is_stable_and_normalized() {
    let probabilities = softmax(&[1000.0, 1000.0, 1000.0]);
    assert_eq!(probabilities.len(), 3);
    for value in &probabilities {
        assert!((value - 1.0 / 3.0).abs() < 1e-6);
    }
}
