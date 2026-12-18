use super::*;
use crate::memory::{rebuild_memory_index, search_memory};
use crate::runtime::http_test_support::host_backed_test_runtime;
use crate::types::{agent_home_workspace_id, BriefKind, BriefRecord, AGENT_HOME_WORKSPACE_ID};

/// A detached agent has no active workspace entry. Its persisted Brief must
/// carry the canonical AgentHome workspace id, which is the default
/// MemorySearch scope, instead of the bare `agent_home` alias.
#[tokio::test]
async fn detached_agent_brief_is_found_by_default_scope_memory_search() -> Result<()> {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let agent_id = host.config().default_agent_id.clone();
    let expected_workspace_id = agent_home_workspace_id(&agent_id);
    assert_ne!(expected_workspace_id, AGENT_HOME_WORKSPACE_ID);

    let marker = "detachedbriefscopemarker";
    let brief = BriefRecord::new(&agent_id, BriefKind::Result, marker, None, None);
    runtime.persist_brief(&brief).await?;

    let stored = runtime
        .brief_by_id(&brief.id)
        .await?
        .expect("brief is persisted");
    assert_eq!(stored.workspace_id, expected_workspace_id);

    // The default search scope is the snapshot workspace of the same agent.
    let storage = runtime.storage();
    let scope = runtime.execution_snapshot().await?.workspace_id;
    assert_eq!(scope.as_deref(), Some(expected_workspace_id.as_str()));
    rebuild_memory_index(storage, scope.as_deref())?;
    let brief_ref = format!("brief:{}", brief.id);
    assert!(search_memory(storage, marker, 10, scope.as_deref(), false)?
        .iter()
        .any(|result| result.source_ref == brief_ref));
    assert!(
        search_memory(storage, marker, 10, Some(AGENT_HOME_WORKSPACE_ID), false)?
            .iter()
            .all(|result| result.source_ref != brief_ref)
    );
    Ok(())
}
