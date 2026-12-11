use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One workspace, with a read-only default. The wire request deliberately has
/// no field for a previous preview or a caller-selected list of roots.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceReconcileRequest {
    #[serde(default)]
    pub apply: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceReconcileOutcome {
    Eligible,
    Archived,
    AlreadyRemoved,
    Present,
    Referenced,
    RepositoryIdentityUnproven,
    Uncertain,
    Failed,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct WorkspaceReconcileRoot {
    pub execution_root_id: String,
    pub outcome: WorkspaceReconcileOutcome,
    pub evidence: String,
    pub next_step: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub released_occupancy_ids: Vec<String>,
}

#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct WorkspaceReconcileSummary {
    pub eligible: usize,
    pub archived: usize,
    pub already_removed: usize,
    pub present: usize,
    pub referenced: usize,
    #[serde(default)]
    pub repository_identity_unproven: usize,
    pub uncertain: usize,
    pub failed: usize,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct WorkspaceReconcileReport {
    pub batch_id: String,
    pub workspace_id: String,
    pub applied: bool,
    pub summary: WorkspaceReconcileSummary,
    pub roots: Vec<WorkspaceReconcileRoot>,
}

#[cfg(test)]
mod tests {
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
}
