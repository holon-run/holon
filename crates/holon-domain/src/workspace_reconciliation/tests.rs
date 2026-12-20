use super::*;
use serde_json::json;

#[test]
fn apply_is_explicit_and_does_not_accept_preview_evidence() {
    assert!(
        !serde_json::from_value::<WorkspaceReconcileRequest>(json!({}))
            .unwrap()
            .apply
    );
    assert!(serde_json::from_value::<WorkspaceReconcileRequest>(
        json!({"apply": true, "roots": ["previous-preview-root"]})
    )
    .is_err());
}
