use super::*;
use crate::runtime_db::current_query::EventPageScan;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admitted_page_ignores_rollback_and_rejects_recreated_identity() -> Result<()> {
    let (_home, host) = fixture().await?;
    let read = |(storage, target): (AppStorage, EventPageTarget)| {
        let reader = host.clone();
        let handle = tokio::runtime::Handle::current();
        async move {
            storage
                .read_block("test.events.admission", move |storage| {
                    let db = storage
                        .runtime_db()?
                        .context("runtime db")?
                        .with_read_scope(
                            crate::runtime_db::read_block::current_scope().context("scope")?,
                        );
                    Ok(reader.operator_finite_event_page_scoped(
                        target,
                        None,
                        None,
                        4,
                        EventLogPageOrder::Desc,
                        EventPageScan { kind: None },
                        &db,
                        &handle,
                        |_| true,
                    ))
                })
                .await
        }
    };
    let mut connection = host.runtime_db().connection()?;
    let admitted = host.admit_event_page("default")?;
    let tx = connection.transaction()?;
    assert_eq!(
        tx.execute("DELETE FROM audit_events WHERE agent_id='default'", [])?,
        4
    );
    let page = read(admitted).await??;
    assert_eq!(page.events().len(), 4);
    tx.rollback()?;
    let admitted = host.admit_event_page("default")?;
    let mut next = host.active_agent_identity("default")?;
    next.incarnation += 1;
    let tx = connection.transaction()?;
    // Replace the identity atomically; dependent rows retain the same agent ID.
    tx.execute_batch("PRAGMA defer_foreign_keys=ON")?;
    tx.execute("DELETE FROM agent_identities WHERE agent_id='default'", [])?;
    crate::runtime_db::evidence::upsert_agent_identity_tx(&tx, &next)?;
    tx.commit()?;
    // The fixture bypassed host publication. Check the durable generation
    // directly, not the admission cache this read must not rely on.
    let generation: u64 = connection.query_row(
        "SELECT json_extract(payload_json,'$.incarnation')
         FROM agent_identities WHERE agent_id='default'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(generation, next.incarnation);
    let Err(error) = read(admitted).await? else {
        panic!("read crossed an incarnation")
    };
    assert!(
        error.to_string().contains("active exact identity"),
        "{error}"
    );
    host.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finite_page_does_not_queue_behind_input_preparation() -> Result<()> {
    let (_home, host) = fixture().await?;
    let identity = host.active_agent_identity("default")?;
    let owner = host
        .inner
        .mutation_owners
        .current_owner("default", identity.incarnation)?;
    for target in [None, Some("other"), Some("default")] {
        let reservations = match target {
            Some(id) => {
                host.reserve_mutation_scopes(&[(id.to_owned(), identity.incarnation)])
                    .await?
            }
            None => Vec::new(),
        };
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        let db = host.runtime_db().clone();
        let preparation = tokio::task::spawn_blocking(move || {
            let _held = reservations;
            if target.is_some() {
                db.read_for_preparation(|tx| {
                    tx.query_row("SELECT count(*) FROM agent_identities", [], |_| Ok(()))?;
                    entered.send(()).unwrap();
                    released.recv_timeout(Duration::from_secs(30))?;
                    Ok(())
                })
            } else {
                entered.send(()).unwrap();
                Ok(())
            }
        });
        ready.await?;
        let (storage, admitted) = host.admit_event_page("default")?;
        let reader = host.clone();
        let handle = tokio::runtime::Handle::current();
        let mut read = tokio::spawn(async move {
            storage
                .read_block("test.events.input_preparation", move |storage| {
                    let db = storage
                        .runtime_db()?
                        .context("runtime db")?
                        .with_read_scope(
                            crate::runtime_db::read_block::current_scope().context("scope")?,
                        );
                    Ok(reader.operator_finite_event_page_scoped(
                        admitted,
                        None,
                        None,
                        4,
                        EventLogPageOrder::Desc,
                        EventPageScan { kind: None },
                        &db,
                        &handle,
                        |_: &AuditEvent| true,
                    ))
                })
                .await
        });
        tokio::select! {
            result = &mut read => {
                let page = result???;
                assert_eq!(page.events().map(|event| event.event_seq).collect::<Vec<_>>(), [4,3,2,1]);
            }
            _ = owner.wait_for_reservation_waiter_for_test() => {
                panic!("finite page queued behind input preparation for {target:?}");
            }
        }
        if target.is_some() {
            release.send(())?;
        }
        preparation.await??;
    }
    host.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bounded_page_keeps_pinned_snapshot_across_append_and_honors_cancel() -> Result<()> {
    for cancel in [false, true] {
        let (_home, host) = fixture().await?;
        let identity = host.active_agent_identity("default")?;
        let (storage, admitted) = host.admit_event_page("default")?;
        let reader_host = host.clone();
        let handle = tokio::runtime::Handle::current();
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        let reader = tokio::spawn(async move {
            storage
                .read_block("test.events.owner_barrier", move |storage| {
                    let scope = crate::runtime_db::read_block::current_scope()
                        .context("registered blocking read scope")?;
                    let db = storage
                        .runtime_db()?
                        .context("runtime database")?
                        .with_read_scope(scope.clone());
                    let mut entered = Some(entered);
                    Ok(reader_host.operator_finite_event_page_scoped(
                        admitted,
                        None,
                        None,
                        1,
                        EventLogPageOrder::Asc,
                        EventPageScan { kind: None },
                        &db,
                        &handle,
                        move |_: &AuditEvent| {
                            if let Some(entered) = entered.take() {
                                entered.send(scope.clone()).expect("reader scope receiver");
                                released
                                    .recv_timeout(Duration::from_secs(30))
                                    .expect("release owner barrier");
                            }
                            true
                        },
                    ))
                })
                .await
        });
        let scope = ready.await?;
        let writer = async {
            let reservations = host
                .reserve_mutation_scopes(&[(identity.agent_id.clone(), identity.incarnation)])
                .await?;
            let event = AuditEvent::legacy("short-operation", serde_json::json!({}));
            host.runtime_db()
                .audit_events()
                .append(Some("default"), &event)?;
            drop(reservations);
            Ok::<_, anyhow::Error>(())
        };
        // Commit while the first candidate is paused inside the snapshot.
        tokio::time::timeout(Duration::from_secs(5), writer).await??;
        if cancel {
            scope.cancel();
        }
        release.send(())?;
        let result = reader.await??;
        if cancel {
            assert!(
                result.is_err(),
                "cancelled preparation must not publish a page"
            );
        } else {
            let page = result?;
            assert_eq!(page.events().len(), 1);
            assert_eq!(page.next_after_seq, Some(1));
            assert_eq!(page.costs.decoded, 1);
            assert_eq!(page.cursor_seq, Some(4));
            drop(page);
        }
        // Fresh requests see the new high-water mark, even after cancellation.
        let page = host
            .operator_event_page("default", None, None, 1, EventLogPageOrder::Asc, |_| {
                Ok(|_: &AuditEvent| true)
            })
            .await?;
        assert_eq!(page.events().len(), 1);
        assert_eq!(page.cursor_seq, Some(5));
        drop(page);
        host.shutdown().await?;
    }
    Ok(())
}
