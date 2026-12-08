use super::*;
use crate::{provider::StubProvider, types::AgentSchedulingPosture};

async fn fixture() -> Result<(tempfile::TempDir, RuntimeHost)> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    host.create_named_agent("web", None).await?;
    store_state(&host, AgentStatus::AwakeIdle)?;
    Ok((home, host))
}

fn store_state(host: &RuntimeHost, status: AgentStatus) -> Result<()> {
    let mut agent = AgentState::new("web");
    agent.status = status;
    host.runtime_db().connection()?.execute(
        "INSERT OR REPLACE INTO agent_states (agent_id, status, updated_at, payload_json)
         VALUES ('web', ?1, '2026-02-01T00:00:00.000Z', ?2)",
        rusqlite::params![
            serde_json::to_value(&agent.status)?.as_str().unwrap(),
            serde_json::to_string(&agent)?,
        ],
    )?;
    Ok(())
}

fn entry(host: &RuntimeHost, roster: bool) -> Result<AgentListEntry> {
    if roster {
        let mut snapshot = host.agent_roster_snapshot()?;
        assert_eq!(snapshot.agents.len(), 1);
        Ok(snapshot.agents.pop().unwrap().agent)
    } else {
        let snapshot = host.agent_projection_snapshot("web")?.unwrap();
        Ok(snapshot.agent)
    }
}

#[tokio::test]
async fn snapshot_storage_view_keeps_original_holder_through_wire_success_and_failure() -> Result<()>
{
    let (_home, host) = fixture().await?;
    for roster in [false, true] {
        let agent = entry(&host, roster)?;
        assert_eq!(
            agent.scheduling_posture.posture,
            AgentSchedulingPosture::Idle
        );
        struct Checked<'a> {
            agent: &'a AgentListEntry,
            fail: bool,
        }
        impl serde::Serialize for Checked<'_> {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                if self.fail {
                    return Err(serde::ser::Error::custom("storage-view fixture failure"));
                }
                serde::Serialize::serialize(self.agent, serializer)
            }
        }
        for fail in [false, true] {
            let result = crate::http::serialize_json(
                "/storage-view-fixture",
                &Checked {
                    agent: &agent,
                    fail,
                },
            );
            assert_eq!(result.is_err(), fail);
            if let Ok(bytes) = result {
                assert_eq!(
                    serde_json::from_slice::<Value>(&bytes)?,
                    serde_json::to_value(&agent)?
                );
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn snapshot_storage_view_preserves_both_real_http_routes() -> Result<()> {
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    let (_home, host) = fixture().await?;
    let expected = serde_json::to_value(entry(&host, false)?)?;
    let router = crate::http::router(crate::http::AppState::for_tcp(host));
    for (uri, pointer) in [
        ("/api/agents/snapshot", "/agents/0/agent"),
        ("/api/agents/web/projection-snapshot", "/projection/agent"),
    ] {
        let response = router
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await?;
        let value: Value = serde_json::from_slice(&body)?;
        assert_eq!(value.pointer(pointer), Some(&expected));
    }
    Ok(())
}
