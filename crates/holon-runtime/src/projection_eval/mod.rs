//! Adapter from the runtime prompt to the deterministic projection evaluator.

pub use holon_context::projection_eval::{
    compare_budget_monotonicity, compare_history_selectors, compare_projection_manifests,
    HistorySelector, ProjectionBindingSummary, ProjectionDiagnostics, ProjectionEvidenceIndex,
    ProjectionEvidenceRef, ProjectionEvidenceRole, ProjectionInvariantResult,
    ProjectionInvariantStatus, ProjectionManifest, ProjectionManifestDiff, ProjectionOutcome,
    ProjectionOwner, ProjectionRepresentation, ProjectionScorecard, ProjectionSectionManifest,
    HISTORY_SELECTOR_SCHEMA_VERSION, PROJECTION_MANIFEST_SCHEMA_VERSION,
    PROJECTION_SCORECARD_SCHEMA_VERSION,
};
