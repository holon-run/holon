use super::*;

#[test]
fn test_checkpoint_prompts_preserve_runtime_private_boundary() {
    assert!(COMPACTION_BOUNDARY_FULL_PROGRESS_CHECKPOINT_PROMPT
        .contains("internal continuity state and has not been delivered to the operator"));
    assert!(CHECKPOINT_RESUME_PROMPT
        .contains("runtime-private continuity state and has not been delivered to the operator"));

    let delta = build_delta_checkpoint_prompt(Some(3), Some(1), "Confirmed A; next inspect B.");
    assert!(delta.contains("Base checkpoint round: 3"));
    assert!(delta.contains("Confirmed A; next inspect B."));
    assert!(delta.contains("runtime-private continuity state"));
}

#[test]
fn test_truncate_preview_caps_oversized_text() {
    let oversized = "x".repeat(DELTA_CHECKPOINT_PREVIEW_LIMIT + 10);
    let preview = truncate_preview(&oversized, DELTA_CHECKPOINT_PREVIEW_LIMIT);
    assert_eq!(preview.chars().count(), DELTA_CHECKPOINT_PREVIEW_LIMIT + 3);
    assert!(preview.ends_with("..."));
}
