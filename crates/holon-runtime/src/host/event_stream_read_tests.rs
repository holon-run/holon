use super::*;
use crate::runtime_db::current_query::append_qualified_event_for_fixture;

async fn read_page(host: &RuntimeHost) -> Result<OwnedEventPageRead> {
    Ok(host
        .operator_event_page("default", None, None, 4, EventLogPageOrder::Desc, |_| {
            Ok(|_: &AuditEvent| true)
        })
        .await?)
}

fn publish_fixture(
    host: &RuntimeHost,
) -> Result<crate::runtime_db::transitions::PostCommitEffects> {
    let identity = host.active_agent_identity("default")?;
    let scope = InputEvidenceScope {
        agent_id: identity.agent_id,
        identity_incarnation: identity.incarnation,
    };
    append_qualified_event_for_fixture(
        host.runtime_db(),
        &scope,
        &host.inner.input_evidence_budget,
        &AuditEvent::legacy(
            "live-qualified",
            serde_json::json!({"message": "unchanged"}),
        ),
    )
}

#[tokio::test]
async fn qualified_stream_live_bus_shares_original_body_and_refuses_raw_foreign_and_changed(
) -> Result<()> {
    let (_home, host) = super::super::tests::fixture().await?;
    let page = read_page(&host).await?;
    let scope = host.event_stream_scope(&page)?;
    drop(page);
    let mut rx = host.subscribe_events();
    let effects = publish_fixture(&host)?;
    let storage = host.agent_storage("default")?;
    assert!(storage.publish_transition_events(&effects).is_empty());
    let published = rx.try_recv()?;
    assert!(std::ptr::eq(&*published.event, &*effects.audit_events[0]));
    let read = scope.live_frame(&published)?;
    assert_eq!(read.event(), &*published.event);
    let raw = PublishedAuditEvent {
        qualified: None,
        ..published.clone()
    };
    assert!(scope.live_frame(&raw).is_err());
    let mut changed = published.clone();
    changed.event = crate::runtime_db::transitions::AuditEventAck::new(AuditEvent::legacy(
        "changed",
        serde_json::json!({}),
    ))?;
    assert!(scope.live_frame(&changed).is_err());
    let wrong_incarnation = EventStreamScope {
        scope: InputEvidenceScope {
            identity_incarnation: scope.scope.identity_incarnation + 1,
            ..scope.scope.clone()
        },
        ledger: scope.ledger.clone(),
    };
    assert!(wrong_incarnation.live_frame(&published).is_err());
    let foreign = EventStreamScope {
        ledger: InputEvidenceBudgetLedger::new(Default::default())?,
        scope: scope.scope.clone(),
    };
    assert!(foreign.live_frame(&published).is_err());
    drop((
        foreign,
        wrong_incarnation,
        raw,
        changed,
        read,
        published,
        effects,
        scope,
        rx,
    ));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn qualified_stream_wire_is_pure() -> Result<()> {
    let (_home, host) = super::super::tests::fixture().await?;
    let page = read_page(&host).await?;
    let scope = host.event_stream_scope(&page)?;
    let effects = publish_fixture(&host)?;
    let published = PublishedAuditEvent {
        agent_id: Some("default".into()),
        event: effects.audit_events[0].clone(),
        qualified: effects
            .current_read_writes
            .as_ref()
            .unwrap()
            .event_notification(&effects.audit_events[0])?,
    };
    let read = scope.live_frame(&published)?;
    let history = scope.history_frame(&page, 0)?;
    host.runtime_db().connection()?.execute_batch(
        "ALTER TABLE audit_events RENAME TO forbidden_stream_events;
         ALTER TABLE agent_identities RENAME TO forbidden_stream_identity;",
    )?;
    let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
    let bytes = read.sse_bytes(read.event())?;
    let replay = history.sse_bytes(history.event())?;
    assert_eq!(denied.attempts(), 0);
    drop(denied);
    let text = std::str::from_utf8(&bytes)?;
    assert!(text.starts_with(&format!(
        "id: {}\nevent: live-qualified\ndata: ",
        read.event().event_seq
    )));
    assert!(text.ends_with("\n\n"));
    let payload = text.split_once("\ndata: ").unwrap().1.trim_end();
    assert_eq!(serde_json::from_str::<AuditEvent>(payload)?, *read.event());
    drop((
        bytes, read, replay, history, scope, page, published, effects,
    ));
    host.runtime_db().connection()?.execute_batch(
        "ALTER TABLE forbidden_stream_events RENAME TO audit_events;
         ALTER TABLE forbidden_stream_identity RENAME TO agent_identities;",
    )?;
    host.shutdown().await?;
    Ok(())
}
