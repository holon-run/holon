use super::*;
use tempfile::tempdir;

#[test]
fn preset_status_reports_missing_and_partial_downloads() {
    let home = tempdir().unwrap();
    let missing = local_onnx_preset_status(home.path(), DEFAULT_LOCAL_ONNX_PRESET).unwrap();
    assert_eq!(missing.phase, "missing");
    assert!(missing.retryable);
    assert!(!missing.cancellable);

    let temporary = managed_local_onnx_dir(home.path(), DEFAULT_LOCAL_ONNX_PRESET)
        .unwrap()
        .with_extension("download");
    fs::create_dir_all(&temporary).unwrap();
    fs::write(temporary.join(PRESET_FILES[0].local_name), b"partial").unwrap();
    let partial = local_onnx_preset_status(home.path(), DEFAULT_LOCAL_ONNX_PRESET).unwrap();
    assert_eq!(partial.phase, "partial");
    assert!(partial.cancellable);
    assert!(partial.downloaded_bytes > 0);
}

#[test]
fn cancelling_preset_removes_partial_download() {
    let home = tempdir().unwrap();
    let directory = managed_local_onnx_dir(home.path(), DEFAULT_LOCAL_ONNX_PRESET).unwrap();
    let temporary = directory.with_extension("download");
    fs::create_dir_all(&temporary).unwrap();
    fs::write(temporary.join(PRESET_FILES[0].local_name), b"partial").unwrap();

    let status = cancel_local_onnx_preset(home.path(), DEFAULT_LOCAL_ONNX_PRESET).unwrap();
    assert_eq!(status.phase, "missing");
    assert!(!temporary.exists());
}
