use crate::{config::AppConfig, host::RuntimeHost, provider::StubProvider, types::AgentState};
use anyhow::Result;
use std::sync::Arc;

async fn fixture() -> Result<(tempfile::TempDir, RuntimeHost)> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    host.create_named_agent("web", None).await?;
    let mut state = serde_json::to_value(AgentState::new("web"))?;
    state["decode_fixture"] = serde_json::json!({
        "nested": [null, {"quoted": "汉字\0\"\\\n{}[]:,"}], "empty": []
    });
    set_state(&host, Some(&serde_json::to_string(&state)?))?;
    Ok((home, host))
}

fn set_state(host: &RuntimeHost, payload: Option<&str>) -> Result<()> {
    let db = host.runtime_db();
    let connection = db.connection()?;
    connection.execute("DELETE FROM agent_states WHERE agent_id = 'web'", [])?;
    if let Some(payload) = payload {
        connection.execute(
            "INSERT INTO agent_states (agent_id, status, updated_at, payload_json)
             VALUES ('web', 'idle', '2026-01-01T00:00:00Z', ?1)",
            [payload],
        )?;
    }
    Ok(())
}

#[tokio::test]
async fn null_state_and_unknown_member_decode_cleanly() -> Result<()> {
    let (_home, host) = fixture().await?;
    set_state(&host, None)?;
    let baseline = host.agent_projection_snapshot("web")?.unwrap();
    assert_eq!(baseline.agent.identity.agent_id, "web");
    assert!(host.agent_projection_snapshot("absent")?.is_none());
    Ok(())
}

#[tokio::test]
async fn malformed_state_reports_decode_error_and_recovers_when_restored() -> Result<()> {
    let (_home, host) = fixture().await?;
    let valid = host
        .runtime_db()
        .agent_projection_snapshot_rows("web")?
        .row
        .and_then(|row| row.agent_state_json);
    set_state(&host, Some("null"))?;
    let error = host.agent_projection_snapshot("web").unwrap_err();
    assert!(format!("{error:#}").contains("unreadable projection agent state payload for web"));
    set_state(&host, valid.as_deref())?;
    let snapshot = host.agent_projection_snapshot("web")?.unwrap();
    assert_eq!(snapshot.agent.identity.agent_id, "web");
    Ok(())
}

#[tokio::test]
async fn decoded_projection_serializes_cleanly_over_http() -> Result<()> {
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    let (_home, host) = fixture().await?;
    let baseline = host.agent_projection_snapshot("web")?.unwrap();
    let response = crate::http::router(crate::http::AppState::for_tcp(host))
        .oneshot(
            Request::builder()
                .uri("/api/agents/web/projection-snapshot")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(
        value["projection"]["agent"],
        serde_json::to_value(&baseline.agent)?
    );
    assert_eq!(
        value["projection"]["relations"],
        serde_json::to_value(&baseline.canonical_relations)?
    );
    Ok(())
}
