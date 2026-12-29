use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::Notify;

use super::*;

fn roster_key() -> ProjectionKey {
    ProjectionKey::AgentsRosterSnapshot("principal".into())
}

// Hold the same guard used by run so tests can fix either lock order
// without scheduler sleeps or a probabilistic concurrent race.
fn pending_leader(gate: &ProjectionGate, key: ProjectionKey) -> LeaderGuard<'_> {
    let permit = Arc::clone(&gate.leaders).try_acquire_owned().unwrap();
    let (state, _) = watch::channel(FlightState::Pending);
    let flight = Arc::new(Flight {
        state,
        scope: None,
        deadline: None,
    });
    gate.state.lock().unwrap().entries.insert(
        key.clone(),
        Entry::InFlight {
            flight: Arc::clone(&flight),
            waiters: HashMap::new(),
        },
    );
    LeaderGuard::new(gate, key, flight, permit)
}

#[tokio::test]
async fn invalidate_before_finish_prevents_fresh_and_stale_publication() {
    tokio::time::pause();
    for result in [
        Ok(Bytes::from_static(b"invalidated")),
        Err(service_unavailable_failure()),
    ] {
        let gate = ProjectionGate::new(1, Duration::from_millis(250));
        gate.run(roster_key(), || async { Ok(Bytes::from_static(b"old")) })
            .await
            .unwrap();
        tokio::time::advance(Duration::from_millis(251)).await;
        let mut leader = pending_leader(&gate, roster_key());
        let flight = Arc::clone(&leader.flight);

        gate.invalidate_agent("agent");
        assert!(matches!(
            leader.finish(result),
            Err(ProjectionGateError::Build(_))
        ));
        assert!(matches!(
            wait_for_flight(flight).await,
            Err(ProjectionGateError::Build(_))
        ));
        let state = gate.state.lock().unwrap();
        assert!(state.entries.is_empty());
        assert!(state.stale.is_empty());
    }
}

#[tokio::test]
async fn failed_flight_delivery_never_reads_a_replacement_fallback() {
    tokio::time::pause();
    let gate = ProjectionGate::new(2, Duration::from_millis(250));
    gate.run(roster_key(), || async { Ok(Bytes::from_static(b"old")) })
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(251)).await;
    let mut leader = pending_leader(&gate, roster_key());
    let flight = Arc::clone(&leader.flight);
    assert!(matches!(
        leader.finish(Err(service_unavailable_failure())),
        Err(ProjectionGateError::StaleServed(_))
    ));

    gate.invalidate_agent("agent");
    gate.run(roster_key(), || async {
        Ok(Bytes::from_static(b"replacement"))
    })
    .await
    .unwrap();
    match wait_for_flight(flight).await {
        Err(ProjectionGateError::StaleServed(bytes)) => {
            assert_eq!(bytes, Bytes::from_static(b"old"));
        }
        other => panic!("expected the committed old fallback, got {other:?}"),
    }
}

#[tokio::test]
async fn finish_before_invalidate_keeps_delivery_but_removes_cache() {
    let gate = ProjectionGate::new(1, Duration::from_millis(250));
    let mut leader = pending_leader(&gate, roster_key());
    let flight = Arc::clone(&leader.flight);
    assert_eq!(
        leader.finish(Ok(Bytes::from_static(b"committed"))).unwrap(),
        Bytes::from_static(b"committed")
    );
    gate.invalidate_agent("agent");
    assert_eq!(
        wait_for_flight(flight).await.unwrap(),
        Bytes::from_static(b"committed")
    );
    let state = gate.state.lock().unwrap();
    assert!(state.entries.is_empty());
    assert!(state.stale.is_empty());
}

#[tokio::test]
async fn invalidated_guard_drop_cannot_remove_or_close_replacement() {
    let gate = ProjectionGate::new(2, Duration::from_millis(250));
    let old_leader = pending_leader(&gate, roster_key());
    let old_flight = Arc::clone(&old_leader.flight);
    gate.invalidate_agent("agent");
    let mut replacement = pending_leader(&gate, roster_key());
    let new_flight = Arc::clone(&replacement.flight);
    drop(old_leader);

    assert!(entry_matches_flight(
        gate.state.lock().unwrap().entries.get(&roster_key()),
        &new_flight
    ));
    assert!(matches!(
        wait_for_flight(old_flight).await,
        Err(ProjectionGateError::Build(_))
    ));
    replacement
        .finish(Ok(Bytes::from_static(b"replacement")))
        .unwrap();
    assert_eq!(
        wait_for_flight(new_flight).await.unwrap(),
        Bytes::from_static(b"replacement")
    );
}

#[tokio::test]
async fn legacy_list_never_selects_an_unhandled_http_stale_fallback() {
    let gate = ProjectionGate::new(4, Duration::ZERO);
    let key = ProjectionKey::AgentsList(None);
    gate.run(key.clone(), || async { Ok(Bytes::from_static(b"[]")) })
        .await
        .unwrap();
    match gate
        .run(key.clone(), || async { Err(service_unavailable_failure()) })
        .await
    {
        Err(ProjectionGateError::Build(failure)) => {
            assert_eq!(failure.status(), StatusCode::SERVICE_UNAVAILABLE);
        }
        other => panic!("expected original build failure, got {other:?}"),
    }
    assert!(!gate.state.lock().unwrap().stale.contains_key(&key));
    assert_eq!(gate.stale_deliveries.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn concurrent_requests_for_the_same_key_share_one_build() {
    let gate = Arc::new(ProjectionGate::new(4, Duration::from_millis(250)));
    let builds = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut requests = Vec::new();

    for _ in 0..50 {
        let gate = Arc::clone(&gate);
        let builds = Arc::clone(&builds);
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);
        requests.push(tokio::spawn(async move {
            gate.run(ProjectionKey::AgentsList(None), || async move {
                builds.fetch_add(1, Ordering::SeqCst);
                started.notify_one();
                release.notified().await;
                Ok(Bytes::from_static(b"shared"))
            })
            .await
        }));
    }

    started.notified().await;
    tokio::task::yield_now().await;
    release.notify_one();
    for request in requests {
        assert_eq!(
            request.await.unwrap().unwrap(),
            Bytes::from_static(b"shared")
        );
    }
    assert_eq!(builds.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cached_bytes_expire_after_the_ttl() {
    tokio::time::pause();
    let gate = ProjectionGate::new(4, Duration::from_millis(250));
    let builds = AtomicUsize::new(0);

    let first = gate
        .run(ProjectionKey::AgentsList(None), || async {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(Bytes::from_static(b"first"))
        })
        .await
        .unwrap();
    let cached = gate
        .run(ProjectionKey::AgentsList(None), || async {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(Bytes::from_static(b"unexpected"))
        })
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(251)).await;
    let rebuilt = gate
        .run(ProjectionKey::AgentsList(None), || async {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(Bytes::from_static(b"rebuilt"))
        })
        .await
        .unwrap();

    assert_eq!(first, Bytes::from_static(b"first"));
    assert_eq!(cached, first);
    assert_eq!(rebuilt, Bytes::from_static(b"rebuilt"));
    assert_eq!(builds.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn cache_miss_prunes_expired_ready_entries() {
    tokio::time::pause();
    let gate = ProjectionGate::new(4, Duration::from_millis(250));

    gate.run(
        ProjectionKey::AgentProjectionSnapshot("removed-agent".into(), "operator".into()),
        || async { Ok(Bytes::from_static(b"stale")) },
    )
    .await
    .unwrap();
    tokio::time::advance(Duration::from_millis(251)).await;
    gate.run(ProjectionKey::AgentsList(None), || async {
        Ok(Bytes::from_static(b"agents"))
    })
    .await
    .unwrap();

    let state = gate.state.lock().unwrap();
    assert!(!state
        .entries
        .contains_key(&ProjectionKey::AgentProjectionSnapshot(
            "removed-agent".into(),
            "operator".into()
        )));
    assert!(state.entries.contains_key(&ProjectionKey::AgentsList(None)));
}

#[tokio::test]
async fn distinct_projection_keys_and_filters_do_not_share_results() {
    let gate = ProjectionGate::new(4, Duration::from_millis(250));
    for (case, key, payload) in [
        (
            "agents_unfiltered",
            ProjectionKey::AgentsList(None),
            b"all-agents".as_slice(),
        ),
        (
            "agents_parent_main",
            ProjectionKey::AgentsList(Some("main".into())),
            b"main-agents",
        ),
        (
            "agents_parent_other",
            ProjectionKey::AgentsList(Some("other".into())),
            b"other-agents",
        ),
        (
            "agent_state_a",
            ProjectionKey::AgentState("agent-a".into()),
            b"agent-a",
        ),
        (
            "agent_state_b",
            ProjectionKey::AgentState("agent-b".into()),
            b"agent-b",
        ),
    ] {
        let expected = Bytes::copy_from_slice(payload);
        let actual = gate
            .run(key, || async { Ok(expected.clone()) })
            .await
            .unwrap_or_else(|err| panic!("case={case}: unexpected error: {err:?}"));
        assert_eq!(actual, expected, "case={case}");
    }
}

#[tokio::test]
async fn saturated_gate_rejects_new_keys_but_allows_existing_waiters() {
    let gate = Arc::new(ProjectionGate::new(1, Duration::from_millis(250)));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let leader = {
        let gate = Arc::clone(&gate);
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);
        tokio::spawn(async move {
            gate.run(ProjectionKey::AgentState("agent-a".into()), || async move {
                started.notify_one();
                release.notified().await;
                Ok(Bytes::from_static(b"agent-a"))
            })
            .await
        })
    };
    started.notified().await;

    let rejected = gate
        .run(ProjectionKey::AgentState("agent-b".into()), || async {
            Ok(Bytes::from_static(b"agent-b"))
        })
        .await;
    assert!(matches!(rejected, Err(ProjectionGateError::Rejected)));

    let waiter = {
        let gate = Arc::clone(&gate);
        tokio::spawn(async move {
            gate.run(ProjectionKey::AgentState("agent-a".into()), || async {
                Ok(Bytes::from_static(b"unexpected"))
            })
            .await
        })
    };
    release.notify_one();

    assert_eq!(
        leader.await.unwrap().unwrap(),
        Bytes::from_static(b"agent-a")
    );
    assert_eq!(
        waiter.await.unwrap().unwrap(),
        Bytes::from_static(b"agent-a")
    );
}

#[tokio::test]
async fn cancelled_leader_releases_the_key_and_waiters() {
    let gate = Arc::new(ProjectionGate::new(1, Duration::from_millis(250)));
    let started = Arc::new(Notify::new());
    let pending = Arc::new(Notify::new());

    let leader = {
        let gate = Arc::clone(&gate);
        let started = Arc::clone(&started);
        let pending = Arc::clone(&pending);
        tokio::spawn(async move {
            gate.run(ProjectionKey::AgentsList(None), || async move {
                started.notify_one();
                pending.notified().await;
                Ok(Bytes::from_static(b"never"))
            })
            .await
        })
    };
    started.notified().await;

    let waiter = {
        let gate = Arc::clone(&gate);
        tokio::spawn(async move {
            gate.run(ProjectionKey::AgentsList(None), || async {
                Ok(Bytes::from_static(b"unexpected"))
            })
            .await
        })
    };
    tokio::task::yield_now().await;
    leader.abort();
    assert!(matches!(
        waiter.await.unwrap(),
        Err(ProjectionGateError::Build(_))
    ));

    let retry = gate
        .run(ProjectionKey::AgentsList(None), || async {
            Ok(Bytes::from_static(b"retry"))
        })
        .await
        .unwrap();
    assert_eq!(retry, Bytes::from_static(b"retry"));
}

#[tokio::test]
async fn cancelled_current_leader_preserves_valid_stale_delivery() {
    tokio::time::pause();
    let gate = ProjectionGate::new(1, Duration::from_millis(250));
    gate.run(roster_key(), || async { Ok(Bytes::from_static(b"first")) })
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(251)).await;

    let leader = pending_leader(&gate, roster_key());
    let flight = Arc::clone(&leader.flight);
    drop(leader);

    match wait_for_flight(flight).await {
        Err(ProjectionGateError::StaleServed(bytes)) => {
            assert_eq!(bytes, Bytes::from_static(b"first"));
        }
        other => panic!(
            "expected cancelled leader's stale fallback, got {:?}",
            other
        ),
    }
    assert_eq!(
        gate.run(roster_key(), || async { Ok(Bytes::from_static(b"retry")) })
            .await
            .unwrap(),
        Bytes::from_static(b"retry")
    );
}

#[tokio::test]
async fn failed_leader_releases_the_key_for_retry() {
    let gate = Arc::new(ProjectionGate::new(1, Duration::from_millis(250)));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let leader = {
        let gate = Arc::clone(&gate);
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);
        tokio::spawn(async move {
            gate.run(ProjectionKey::AgentsList(None), || async move {
                started.notify_one();
                release.notified().await;
                Err(ProjectionFailure {
                    state_diagnostic: None,
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    body: json!({ "error": "failed" }),
                })
            })
            .await
        })
    };
    started.notified().await;

    let waiter = {
        let gate = Arc::clone(&gate);
        tokio::spawn(async move {
            gate.run(ProjectionKey::AgentsList(None), || async {
                Ok(Bytes::from_static(b"unexpected"))
            })
            .await
        })
    };
    tokio::task::yield_now().await;
    release.notify_one();

    assert!(matches!(
        leader.await.unwrap(),
        Err(ProjectionGateError::Build(_))
    ));
    assert!(matches!(
        waiter.await.unwrap(),
        Err(ProjectionGateError::Build(_))
    ));

    let retry = gate
        .run(ProjectionKey::AgentsList(None), || async {
            Ok(Bytes::from_static(b"retry"))
        })
        .await
        .unwrap();
    assert_eq!(retry, Bytes::from_static(b"retry"));
}

fn service_unavailable_failure() -> ProjectionFailure {
    ProjectionFailure {
        state_diagnostic: None,
        status: StatusCode::SERVICE_UNAVAILABLE,
        body: json!({
            "error": "roster snapshot assembly exceeded the budget",
            "retryable": true,
        }),
    }
}

#[tokio::test]
async fn observer_stale_fallback_never_crosses_principals() {
    tokio::time::pause();
    for (key_a, key_b) in [
        (
            ProjectionKey::AgentsRosterSnapshot("user-a".into()),
            ProjectionKey::AgentsRosterSnapshot("user-b".into()),
        ),
        (
            ProjectionKey::AgentProjectionSnapshot("web".into(), "user-a".into()),
            ProjectionKey::AgentProjectionSnapshot("web".into(), "user-b".into()),
        ),
    ] {
        let gate = ProjectionGate::new(4, Duration::from_millis(250));
        gate.run(key_a.clone(), || async {
            Ok(Bytes::from_static(b"user-a"))
        })
        .await
        .unwrap();
        tokio::time::advance(Duration::from_millis(251)).await;
        assert!(matches!(
            gate.run(key_b, || async { Err(service_unavailable_failure()) })
                .await,
            Err(ProjectionGateError::Build(_))
        ));
        assert!(matches!(
            gate.run(key_a, || async { Err(service_unavailable_failure()) })
                .await,
            Err(ProjectionGateError::StaleServed(bytes)) if bytes == Bytes::from_static(b"user-a")
        ));
    }
}

#[tokio::test]
async fn retryable_failure_serves_last_good_bytes_and_releases_the_key() {
    tokio::time::pause();
    let gate = ProjectionGate::new(4, Duration::from_millis(250));
    let builds = AtomicUsize::new(0);

    let first = gate
        .run(roster_key(), || async {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(Bytes::from_static(b"first"))
        })
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(251)).await;

    let stale = gate
        .run(roster_key(), || async {
            builds.fetch_add(1, Ordering::SeqCst);
            Err(service_unavailable_failure())
        })
        .await;
    match stale {
        Err(ProjectionGateError::StaleServed(bytes)) => {
            assert_eq!(bytes, Bytes::from_static(b"first"))
        }
        other => panic!("expected stale fallback, got {:?}", other),
    }
    assert_eq!(first, Bytes::from_static(b"first"));

    let rebuilt = gate
        .run(roster_key(), || async {
            builds.fetch_add(1, Ordering::SeqCst);
            Ok(Bytes::from_static(b"rebuilt"))
        })
        .await
        .unwrap();
    assert_eq!(rebuilt, Bytes::from_static(b"rebuilt"));
    assert_eq!(builds.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn non_retryable_or_non_503_failures_surface_instead_of_stale_fallback() {
    tokio::time::pause();
    for (case, failure, expected_code, expected_retryable) in [
        (
            "internal_server_error",
            ProjectionFailure {
                state_diagnostic: None,
                status: StatusCode::INTERNAL_SERVER_ERROR,
                body: json!({ "error": "failed" }),
            },
            None,
            None,
        ),
        (
            "non_retryable_quarantine_503",
            ProjectionFailure {
                state_diagnostic: None,
                status: StatusCode::SERVICE_UNAVAILABLE,
                body: json!({
                    "error": "runtime database is quarantined",
                    "code": "runtime_db_quarantined",
                    "retryable": false,
                }),
            },
            Some("runtime_db_quarantined"),
            Some(false),
        ),
    ] {
        let gate = ProjectionGate::new(4, Duration::from_millis(250));
        gate.run(roster_key(), || async { Ok(Bytes::from_static(b"first")) })
            .await
            .unwrap();
        tokio::time::advance(Duration::from_millis(251)).await;

        let expected_status = failure.status;
        let surfaced = gate.run(roster_key(), || async { Err(failure) }).await;
        match surfaced {
            Err(ProjectionGateError::Build(actual)) => {
                assert_eq!(actual.status, expected_status, "case={case}");
                assert_eq!(actual.error_code(), expected_code, "case={case}");
                assert_eq!(actual.retryable(), expected_retryable, "case={case}");
            }
            other => panic!("case={case}: expected Build failure, got {other:?}"),
        }
        assert_eq!(
            gate.stale_deliveries.load(Ordering::Relaxed),
            0,
            "case={case}"
        );
    }
}

#[tokio::test]
async fn stale_fallback_expires_after_max_age() {
    tokio::time::pause();
    let gate = ProjectionGate::new_with_stale_max_age(
        4,
        Duration::from_millis(250),
        Duration::from_millis(300),
    );

    gate.run(roster_key(), || async { Ok(Bytes::from_static(b"first")) })
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(251)).await;
    let still_fresh = gate
        .run(roster_key(), || async {
            Err(service_unavailable_failure())
        })
        .await;
    match still_fresh {
        Err(ProjectionGateError::StaleServed(bytes)) => {
            assert_eq!(bytes, Bytes::from_static(b"first"))
        }
        other => panic!("expected stale fallback, got {:?}", other),
    }

    tokio::time::advance(Duration::from_millis(100)).await;
    let expired = gate
        .run(roster_key(), || async {
            Err(service_unavailable_failure())
        })
        .await;
    assert!(matches!(expired, Err(ProjectionGateError::Build(_))));

    // The expired entry is dropped so long-lived processes do not keep
    // per-key stale bytes forever; the expiration stays observable via
    // the stale_expired diagnostics counter.
    assert!(gate
        .state
        .lock()
        .expect("projection gate lock poisoned")
        .stale
        .is_empty());
    let snapshot = diagnostics::performance_snapshot();
    assert!(snapshot.projection_gate.stale_expired >= 1);
}

#[tokio::test]
async fn stale_entries_for_other_keys_are_swept_on_insert() {
    tokio::time::pause();
    let gate = ProjectionGate::new_with_stale_max_age(
        4,
        Duration::from_millis(250),
        Duration::from_millis(300),
    );

    gate.run(roster_key(), || async { Ok(Bytes::from_static(b"roster")) })
        .await
        .unwrap();
    // Advance beyond stale_max_age without touching the roster key again.
    tokio::time::advance(Duration::from_millis(400)).await;
    let expired_before = diagnostics::performance_snapshot()
        .projection_gate
        .stale_expired;

    // A successful build on a different key sweeps the expired roster
    // entry even though its key is never accessed again.
    gate.run(
        ProjectionKey::AgentProjectionSnapshot("agent-1".to_string(), "principal".to_string()),
        || async { Ok(Bytes::from_static(b"projection")) },
    )
    .await
    .unwrap();

    let state = gate.state.lock().expect("projection gate lock poisoned");
    assert!(!state.stale.contains_key(&roster_key()));
    assert!(state
        .stale
        .contains_key(&ProjectionKey::AgentProjectionSnapshot(
            "agent-1".to_string(),
            "principal".to_string()
        )));
    drop(state);
    let expired_after = diagnostics::performance_snapshot()
        .projection_gate
        .stale_expired;
    assert!(expired_after >= expired_before + 1);
}

#[tokio::test]
async fn stale_delivery_test_counts_are_isolated_per_gate() {
    tokio::time::pause();
    let gate = ProjectionGate::new(1, Duration::from_millis(1));
    let other = ProjectionGate::new(1, Duration::from_millis(1));
    gate.run(roster_key(), || async { Ok(Bytes::from_static(b"first")) })
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(2)).await;
    assert!(matches!(
        gate.run(roster_key(), || async {
            Err(service_unavailable_failure())
        })
        .await,
        Err(ProjectionGateError::StaleServed(_))
    ));
    assert_eq!(gate.stale_deliveries.load(Ordering::Relaxed), 1);
    assert_eq!(other.stale_deliveries.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn waiters_receive_stale_bytes_when_leader_fails_retryably() {
    tokio::time::pause();
    let gate = Arc::new(ProjectionGate::new(4, Duration::from_millis(250)));
    gate.run(roster_key(), || async { Ok(Bytes::from_static(b"first")) })
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(251)).await;

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let leader = {
        let gate = Arc::clone(&gate);
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);
        tokio::spawn(async move {
            gate.run(roster_key(), || async move {
                started.notify_one();
                release.notified().await;
                Err(service_unavailable_failure())
            })
            .await
        })
    };
    started.notified().await;
    let waiter = {
        let gate = Arc::clone(&gate);
        tokio::spawn(async move {
            gate.run(roster_key(), || async {
                Ok(Bytes::from_static(b"unexpected"))
            })
            .await
        })
    };
    tokio::task::yield_now().await;
    release.notify_one();

    for task in [leader, waiter] {
        match task.await.unwrap() {
            Err(ProjectionGateError::StaleServed(bytes)) => {
                assert_eq!(bytes, Bytes::from_static(b"first"))
            }
            other => panic!("expected stale fallback, got {:?}", other),
        }
    }
}

#[tokio::test]
async fn agent_state_and_runtime_status_serve_bounded_stale_without_caching_ready_or_masking_reconciliation(
) {
    tokio::time::pause();
    let gate = ProjectionGate::new_with_stale_max_age(
        4,
        Duration::from_secs(30),
        Duration::from_millis(500),
    );
    for key in [
        ProjectionKey::AgentStateEpoch {
            agent_id: "agent-1".into(),
            incarnation: 1,
            identity_revision: 1,
        },
        ProjectionKey::RuntimeStatus,
    ] {
        let builds = AtomicUsize::new(0);
        let first = gate
            .run(key.clone(), || async {
                builds.fetch_add(1, Ordering::SeqCst);
                Ok(Bytes::from_static(b"cut-1"))
            })
            .await
            .unwrap();
        let second = gate
            .run(key.clone(), || async {
                builds.fetch_add(1, Ordering::SeqCst);
                Ok(Bytes::from_static(b"cut-2"))
            })
            .await
            .unwrap();
        assert_eq!(first, Bytes::from_static(b"cut-1"));
        assert_eq!(
            second,
            Bytes::from_static(b"cut-2"),
            "{key:?} must not TTL-cache Ready entries across healthy calls"
        );
        assert_eq!(builds.load(Ordering::SeqCst), 2);

        // Transient runtime_db_busy falls back to bounded stale bytes.
        let busy = ProjectionFailure {
            state_diagnostic: None,
            status: StatusCode::SERVICE_UNAVAILABLE,
            body: json!({
                "error": "runtime db busy",
                "code": "runtime_db_busy",
                "retryable": true,
            }),
        };
        match gate.run(key.clone(), || async { Err(busy) }).await {
            Err(ProjectionGateError::StaleServed(bytes)) => {
                assert_eq!(bytes, Bytes::from_static(b"cut-2"));
            }
            other => panic!("expected StaleServed for {key:?}, got {other:?}"),
        }

        // Identity-change/rename reconciliation must never be masked by stale bytes.
        let reconciling = ProjectionFailure {
            state_diagnostic: None,
            status: StatusCode::SERVICE_UNAVAILABLE,
            body: json!({
                "error": "reconciling",
                "code": "agent_reconciliation_pending",
                "retryable": true,
            }),
        };
        match gate.run(key.clone(), || async { Err(reconciling) }).await {
            Err(ProjectionGateError::Build(actual)) => {
                assert_eq!(actual.error_code(), Some("agent_reconciliation_pending"));
            }
            other => panic!("reconciliation must surface directly, got {other:?}"),
        }
    }

    // Bumping identity_revision or incarnation must not reuse the prior epoch's stale cut.
    let next_revision_key = ProjectionKey::AgentStateEpoch {
        agent_id: "agent-1".into(),
        incarnation: 1,
        identity_revision: 2,
    };
    assert!(matches!(
        gate.run(next_revision_key, || async {
            Err(service_unavailable_failure())
        })
        .await,
        Err(ProjectionGateError::Build(_))
    ));

    // Sustained saturation beyond stale_max_age expires the fallback and surfaces 503 honestly.
    tokio::time::advance(Duration::from_millis(600)).await;
    assert!(matches!(
        gate.run(ProjectionKey::RuntimeStatus, || async {
            Err(service_unavailable_failure())
        })
        .await,
        Err(ProjectionGateError::Build(_))
    ));
}
