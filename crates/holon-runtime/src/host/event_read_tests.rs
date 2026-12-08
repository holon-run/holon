use super::*;
use crate::{
    provider::StubProvider, runtime::resident_input_evidence::InputEvidenceScope,
    runtime_db::current_query::append_qualified_event_for_fixture,
};

#[cfg(holon_lib_test_shard = "d")]
#[path = "event_page_barrier_tests.rs"]
mod barrier;

pub(super) use crate::runtime::http_test_support::qualified_event_history_fixture as fixture;

struct BorrowedEvents<'a>(&'a OwnedEventPageRead);

impl serde::Serialize for BorrowedEvents<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.0.events().len()))?;
        for event in self.0.events() {
            seq.serialize_element(event)?;
        }
        seq.end()
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn finite_history_cold_read_matches_original_page_without_activation_or_live_publication(
) -> Result<()> {
    let (_home, host) = fixture().await?;
    let identity = host.ensure_default_agent_identity()?;
    host.runtime_db().connection()?.execute_batch(
        "DROP TABLE IF EXISTS current_read_qualification; DROP TABLE IF EXISTS current_read_revisions;",
    )?;
    let storage = host.agent_storage_read_only("default")?;
    // An ordinary append is visible in cold history without live authority.
    let event = AuditEvent::legacy(
        "startup_external_side_effect_indeterminate",
        serde_json::json!({"index": 4}),
    );
    host.runtime_db()
        .audit_events()
        .append(Some(&identity.agent_id), &event)?;
    let columns = "SELECT identity_incarnation,current_read_revision
                   FROM audit_events WHERE audit_event_id=?1";
    let revision: (u64, Option<u64>) =
        host.runtime_db()
            .connection()?
            .query_row(columns, [&event.id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    assert_eq!(revision, (identity.incarnation, None));
    for order in [EventLogPageOrder::Asc, EventLogPageOrder::Desc] {
        let expected = storage.read_event_page_matching(None, Some(0), 1, order, |event| {
            event.data["index"].as_u64().unwrap() % 2 == 0
        })?;
        let page = host
            .operator_event_page("default", None, Some(0), 1, order, |_| {
                Ok(|event: &AuditEvent| event.data["index"].as_u64().unwrap() % 2 == 0)
            })
            .await?;
        assert_eq!(
            page.events().collect::<Vec<_>>(),
            expected.events.iter().collect::<Vec<_>>()
        );
        assert_eq!(
            (page.has_older, page.has_newer),
            (expected.has_older, expected.has_newer)
        );
        assert_eq!(page.cursor_seq, Some(5));
        drop(page);
    }
    assert!(host.inner.runtimes.read().await.agents.is_empty());
    let after: (u64, Option<u64>) =
        host.runtime_db()
            .connection()?
            .query_row(columns, [&event.id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    assert_eq!(
        after, revision,
        "reads must not create Current publications"
    );
    // An otherwise visible history body cannot override the address tombstone.
    host.runtime_db().connection()?.execute(
        "INSERT INTO current_read_prune_tombstones
         SELECT agent_id,identity_incarnation,'event',audit_event_id,1
         FROM audit_events WHERE audit_event_id=?1",
        [&event.id],
    )?;
    let restored_id = event.id.as_str();
    let page = host
        .operator_event_page("default", None, Some(0), 5, EventLogPageOrder::Asc, |_| {
            Ok(|candidate: &AuditEvent| candidate.id == restored_id)
        })
        .await?;
    assert_eq!(page.events().len(), 0);
    drop(page);
    host.shutdown().await?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn finite_history_wire_is_pure_after_read() -> Result<()> {
    let (_home, host) = fixture().await?;
    let page = host
        .operator_event_page("default", None, None, 2, EventLogPageOrder::Desc, |_| {
            Ok(|_: &AuditEvent| true)
        })
        .await?;
    // Serializing a qualified read is pure: it must not return to SQLite.
    host.runtime_db().connection()?.execute_batch(
        "ALTER TABLE audit_events RENAME TO forbidden_history_events;
         ALTER TABLE agent_identities RENAME TO forbidden_history_identity;",
    )?;
    let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
    let bytes = page.json_bytes(&BorrowedEvents(&page))?;
    assert_eq!(denied.attempts(), 0);
    drop(denied);
    let decoded: Vec<AuditEvent> = serde_json::from_slice(&bytes)?;
    assert_eq!(decoded.len(), 2);
    drop((page, bytes));
    host.runtime_db().connection()?.execute_batch(
        "ALTER TABLE forbidden_history_events RENAME TO audit_events;
         ALTER TABLE forbidden_history_identity RENAME TO agent_identities;",
    )?;
    host.shutdown().await?;
    Ok(())
}
