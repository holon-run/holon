use super::*;
use crate::types::{WorkItemRecord, WorkItemState};
use tempfile::tempdir;

#[test]
fn query_plan_artifact_reports_not_recorded_when_metadata_and_file_are_absent() {
    let agent_home = tempdir().unwrap();
    let record = WorkItemRecord::new("default", "without a plan", WorkItemState::Open);

    assert_eq!(
        query_plan_artifact(agent_home.path(), &record),
        PlanArtifactQuery::NotRecorded
    );
}

#[test]
fn loaded_observation_never_creates_an_unrecorded_or_missing_plan() {
    let home = tempdir().unwrap();
    for recorded in [false, true] {
        assert_eq!(
            observe_plan_artifact(home.path(), "default", "work-a", recorded).unwrap(),
            if recorded {
                PlanArtifactQuery::Missing
            } else {
                PlanArtifactQuery::NotRecorded
            },
        );
        assert!(!home.path().join("work-items").exists());
    }
}
