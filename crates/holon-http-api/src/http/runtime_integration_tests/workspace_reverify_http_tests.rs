use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use chrono::DateTime;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::*;
use crate::system::WorkspaceAccessMode;
use crate::types::{
    AgentDeletionFailureKind, AgentDeletionPhase, AgentDeletionRequiredInput, AgentDeletionStatus,
    WorkspaceOccupancyRecord, HOLON_CALLER_AGENT_ID_HEADER,
};

async fn post_resolve(
    app: &axum::Router,
    target: &str,
    caller: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(format!("/api/control/agents/{target}/deletion/resolve"))
        .header("content-type", "application/json");
    if let Some(caller) = caller {
        builder = builder.header(HOLON_CALLER_AGENT_ID_HEADER, caller);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, json)
}

#[tokio::test]
async fn reverify_workspace_http_resolve_returns_200_and_409_and_respects_peer_control_plane() {
    let (_home, host) = test_host();
    host.ensure_default_agent_identity().unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));
    let db = host.runtime_db();

    let parent_a = host.config().default_agent_id.clone();
    // Verify peer control-plane matrix: explicit target B with no declaration,
    // caller A, and caller B all obey the same admission and validation rules.
    for (idx, caller) in [None, Some(parent_a.as_str()), Some("target-http-2")]
        .into_iter()
        .enumerate()
    {
        let agent_id = format!("target-http-{idx}");
        let identity =
            fixture::seed_supervised_ephemeral_child(&host, &parent_a, &agent_id).unwrap();
        let acquired = DateTime::parse_from_rfc3339("2026-12-18T19:40:55.973Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let released = DateTime::parse_from_rfc3339("2026-12-18T20:04:31.082354443Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let occ = WorkspaceOccupancyRecord {
            occupancy_id: format!("occ-http-{idx}"),
            execution_root_id: format!("canonical_root:agent_home:{agent_id}"),
            workspace_id: format!("agent_home:{agent_id}"),
            holder_agent_id: agent_id.clone(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: acquired,
            released_at: Some(released),
        };
        let payload_json = serde_json::to_string(&occ).unwrap();
        // Temporarily insert malformed released_at so real pipeline parks at Workspace.
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO workspace_occupancies
                 (occupancy_id, execution_root_id, workspace_id, holder_agent_id, access_mode, acquired_at, released_at, payload_json)
                 VALUES (?1, ?2, ?3, ?4, 'exclusive_write', ?5, 'bad-ts', ?6)",
                rusqlite::params![
                    occ.occupancy_id,
                    occ.execution_root_id,
                    occ.workspace_id,
                    occ.holder_agent_id,
                    "2026-12-18T19:40:55.973Z",
                    payload_json,
                ],
            )?;
            Ok(())
        })
        .unwrap();

        let (_, real_job, _) = host
            .begin_public_agent_deletion(&agent_id, false, "operator")
            .await
            .unwrap();
        // #5597 legacy released_at occupancy mismatch parking belongs to policy_version = 1.
        db.transaction(|tx| {
            tx.execute(
                "UPDATE deletion_handoffs SET policy_version = 1 WHERE deletion_id = ?1",
                [&real_job.deletion_id],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(fixture::execute_deletion_job_for_agent(&host, &agent_id)
            .await
            .is_err());

        // Restore the occupancy row to legacy +00:00 full-precision UTC and stamp
        // the parked job as Class 1 RetryBudgetExhausted / AbandonDecision (attempts=50).
        let (_, parked) = host.operator_agent_deletion_status(&agent_id).unwrap();
        let mut parked = parked.unwrap();
        parked.status = AgentDeletionStatus::NeedsAttention;
        parked.phase = AgentDeletionPhase::Workspace;
        parked.attempts = 50;
        parked.failure_kind = Some(AgentDeletionFailureKind::RetryBudgetExhausted);
        parked.required_input = Some(AgentDeletionRequiredInput::AbandonDecision);
        parked.last_error =
            Some("deletion phase Workspace failed: inconsistent workspace occupancy".into());
        parked.workspace_conflict = None;
        db.agent_deletions().update(&parked).unwrap();
        db.transaction(|tx| {
            tx.execute(
                "UPDATE workspace_occupancies SET released_at = ?1 WHERE occupancy_id = ?2",
                rusqlite::params![released.to_rfc3339(), occ.occupancy_id],
            )?;
            Ok(())
        })
        .unwrap();

        // Wrong deletion_id -> 409 Conflict, state untouched.
        let (status, _) = post_resolve(
            &app,
            &agent_id,
            caller,
            json!({
                "decision": {
                    "reverify_workspace": {
                        "incarnation": identity.incarnation,
                        "deletion_id": "wrong-deletion-id"
                    }
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Wrong incarnation -> 409 Conflict, state untouched.
        let (status, _) = post_resolve(
            &app,
            &agent_id,
            caller,
            json!({
                "decision": {
                    "reverify_workspace": {
                        "incarnation": identity.incarnation + 5,
                        "deletion_id": parked.deletion_id
                    }
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Correct per-job reverify_workspace -> 200 OK, Pending at Workspace, attempts preserved!
        let (status, body) = post_resolve(
            &app,
            &agent_id,
            caller,
            json!({
                "decision": {
                    "reverify_workspace": {
                        "incarnation": identity.incarnation,
                        "deletion_id": parked.deletion_id
                    }
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(body["ok"], true);
        assert_eq!(body["job"]["deletion_id"], parked.deletion_id);
        assert_eq!(body["job"]["status"], "pending");
        assert_eq!(body["job"]["phase"], "workspace");
        assert_eq!(body["job"]["attempts"], 50);
        assert_eq!(
            body["job"]["workspace_reverify"]["legacy_occupancy_ids"],
            json!([occ.occupancy_id])
        );
    }

    host.shutdown().await.unwrap();
}
