use super::*;
use crate::runtime::tests::support::{context_config, tempdir, StubProvider};
use crate::runtime_db::repositories::timestamp;
use chrono::{NaiveDate, TimeZone};
fn runtime(home: &std::path::Path) -> Result<RuntimeHandle> {
    RuntimeHandle::new(
        "scheduling-wire",
        home.into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "scheduling-wire".into(),
        context_config(),
    )
}

#[tokio::test]
async fn actual_timer_tool_reads_hold_material_through_serialization_without_timer_sql(
) -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    let timer = runtime
        .schedule_timer(3_600_000, None, Some("actual timer wire".into()))
        .await?;
    drop(runtime.acquire_timer_record_read(&timer.id).await?);
    drop(runtime.acquire_scheduling_records_read(100).await?);
    // This output-only delta must not race the initial Context resource refresh.
    runtime.join_resource_worker().await?;
    let read = runtime.acquire_timer_record_read(&timer.id).await?;
    let wire = crate::tool::tools::serialize_success(
        crate::tool::names::GET_TIMER,
        read.record()?.unwrap(),
    )?;
    assert_eq!(wire.envelope.result.as_ref().unwrap()["id"], timer.id);
    drop(read);
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch("ALTER TABLE timers RENAME TO wire_timers_forbidden; ALTER TABLE timer_wakes RENAME TO wire_wakes_forbidden; ALTER TABLE external_triggers RENAME TO wire_triggers_forbidden")?;Ok(())
    })?;
    let actual =
        crate::tool::tools::timer::get(&runtime, &serde_json::json!({"timer_id":timer.id})).await?;
    assert_eq!(actual.envelope.result.as_ref().unwrap()["id"], timer.id);
    let list = crate::tool::tools::timer::list(&runtime, &serde_json::json!({"limit":100})).await?;
    assert_eq!(
        list.envelope.result.as_ref().unwrap()["timers"][0]["id"],
        timer.id
    );
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch("ALTER TABLE wire_triggers_forbidden RENAME TO external_triggers; ALTER TABLE wire_wakes_forbidden RENAME TO timer_wakes; ALTER TABLE wire_timers_forbidden RENAME TO timers")?;Ok(())
    })?;
    runtime.cancel_timer(&timer.id).await?;
    Ok(())
}

#[tokio::test]
async fn exact_timer_query_rejects_foreign_before_body_decode_and_never_adopts_raw_late_timer(
) -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    let at = runtime.now();
    let foreign = TimerRecord {
        paused_remaining_ms: None,
        schedule_generation: 0,
        calendar: None,
        id: "foreign-wire-timer".into(),
        agent_id: "foreign-agent".into(),
        created_at: at,
        duration_ms: 3600000,
        interval_ms: None,
        repeat: false,
        status: TimerStatus::Active,
        content: holon_domain::TimerContent::default(),
        next_fire_at: Some(at + chrono::Duration::hours(1)),
        last_fired_at: None,
        fire_count: 0,
    };
    runtime.runtime_db().transaction(|tx| {
        crate::runtime_db::repositories::upsert_timer_tx(tx, &foreign)?;
        tx.execute(
            "UPDATE timers SET payload_json='bad-foreign-body' WHERE timer_id=?1",
            [&foreign.id],
        )?;
        Ok(())
    })?;
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let error = runtime
        .acquire_timer_record_read(&foreign.id)
        .await
        .err()
        .context("foreign Timer cannot be exposed")?;
    assert_eq!(
        error
            .downcast_ref::<RuntimeError>()
            .unwrap()
            .descriptor()
            .code,
        "timer_not_found"
    );
    assert_eq!(
        runtime.inner.mutation_owner.capture()?.unwrap().token,
        root.token
    );
    let late = TimerRecord {
        id: "raw-late-own-timer".into(),
        agent_id: "scheduling-wire".into(),
        ..foreign
    };
    runtime.runtime_db().transaction(|tx| {
        crate::runtime_db::repositories::upsert_timer_tx(tx, &late)?;
        Ok(())
    })?;
    let error = runtime
        .acquire_timer_record_read(&late.id)
        .await
        .err()
        .context("late raw Timer cannot be adopted")?;
    assert!(
        matches!(
            error.downcast_ref::<crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError>(),
            Some(
                crate::runtime_db::scheduling_snapshot::SchedulingSnapshotError::NeedsPreparation(
                    _
                )
            )
        ),
        "{error:#}"
    );
    assert_eq!(
        runtime.inner.mutation_owner.capture()?.unwrap().token,
        root.token
    );
    let aliases: usize = runtime.runtime_db().connection()?.query_row(
        "SELECT COUNT(*) FROM timers WHERE timer_id IN ('foreign-wire-timer','raw-late-own-timer') AND scheduling_publication_revision IS NOT NULL",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(aliases, 0);
    Ok(())
}

#[tokio::test]
async fn loaded_host_scheduling_dto_keeps_material_until_synchronous_wire_build() -> Result<()> {
    let (_home, host, runtime) = crate::runtime::tests::support::host_backed_test_runtime().await;
    runtime.wait_for_bootstrap().await?;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let refresh = runtime.hold_resource_refresh_for_test().await?;
    let timer = runtime.schedule_timer(3_600_000, None, None).await?;
    drop(runtime.acquire_scheduling_records_read(50).await?);
    let projection = host
        .operator_agent_state_projection(runtime.instance_agent_id(), 40, 50)
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    assert!(projection.material._scheduling.is_some());
    let value = serde_json::to_value(&projection.timers)?;
    assert_eq!(value[0]["id"], timer.id);
    drop(projection);
    runtime.cancel_timer(&timer.id).await?;
    drop(refresh);
    drop(run_loop);
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn loaded_host_state_query_observes_last_cut_without_recovering_original_timer_cancel_ack(
) -> Result<()> {
    let (_home, host, runtime) = crate::runtime::tests::support::host_backed_test_runtime().await;
    runtime.wait_for_bootstrap().await?;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let refresh = runtime.hold_resource_refresh_for_test().await?;
    let timer = runtime
        .schedule_timer(3_600_000, None, Some("Known Timer cancellation".into()))
        .await?;
    drop(runtime.acquire_scheduling_records_read(50).await?);
    let published = host
        .operator_agent_state_projection(runtime.instance_agent_id(), 40, 50)
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    let mut observation = published.observation.context("State observation missing")?;
    assert_eq!(
        observation.status,
        crate::types::AgentListObservationStatus::Current
    );
    assert!(published.timers.iter().any(|record| record.id == timer.id));
    runtime.inject_next_transition_fault(
        crate::runtime_db::transitions::TransitionFaultPoint::BeforeCacheUpdate,
    );
    let error = runtime
        .cancel_timer(&timer.id)
        .await
        .err()
        .context("injected publication failure missing")?;
    assert!(
        format!("{error:#}").contains("publication requires reconciliation"),
        "{error:#}"
    );
    assert!(
        matches!(
            runtime.inner.mutation_owner.capture(),
            Err(crate::runtime::mutation_owner::MutationOwnerError::NeedsReconcile(_))
        ),
        "original ACK must remain gated before query recovery"
    );
    let sql_snapshot = || -> Result<(String, u64, usize)> {
        let connection = runtime.runtime_db().connection()?;
        let status = connection.query_row(
            "SELECT status FROM timers WHERE timer_id=?1",
            [&timer.id],
            |row| row.get(0),
        )?;
        let revision = connection.query_row(
            "SELECT revision FROM scheduling_domain_current WHERE agent_id=?1",
            rusqlite::params![runtime.instance_agent_id()],
            |row| row.get(0),
        )?;
        let receipts =
            connection.query_row("SELECT COUNT(*) FROM input_mutation_receipts", [], |row| {
                row.get(0)
            })?;
        Ok((status, revision, receipts))
    };
    let before = sql_snapshot()?;
    assert_eq!(before.0, "cancelled");
    let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
    let projection = host
        .operator_agent_state_projection(runtime.instance_agent_id(), 40, 50)
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    observation.status = crate::types::AgentListObservationStatus::ReconciliationPending;
    assert_eq!(projection.observation, Some(observation));
    assert_eq!(projection.agent.agent, published.agent.agent);
    assert_eq!(
        serde_json::to_value(&projection.tasks)?,
        serde_json::to_value(&published.tasks)?
    );
    assert_eq!(
        serde_json::to_value(&projection.waits)?,
        serde_json::to_value(&published.waits)?
    );
    assert_eq!(
        serde_json::to_value(&projection.timers)?,
        serde_json::to_value(&published.timers)?
    );
    assert_eq!(denied.attempts(), 0);
    drop(denied);
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(crate::runtime::mutation_owner::MutationOwnerError::NeedsReconcile(_))
    ));
    assert_eq!(sql_snapshot()?, before);
    drop((projection, published));
    // The Scheduling owner, not State GET, recovers the original ACK.
    drop(runtime.acquire_scheduling_records_read(50).await?);
    let projection = host
        .operator_agent_state_projection(runtime.instance_agent_id(), 40, 50)
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    let recovered = projection
        .observation
        .context("State observation missing")?;
    assert_eq!(
        recovered.status,
        crate::types::AgentListObservationStatus::Current
    );
    assert!(recovered.publication_generation > observation.publication_generation);
    assert!(projection.timers.iter().all(|record| record.id != timer.id));
    let root = runtime
        .inner
        .mutation_owner
        .capture()?
        .context("query did not publish recovered root")?;
    let scheduling = root
        .scheduling
        .as_ref()
        .context("query dropped Scheduling")?;
    assert_eq!(scheduling.scope().agent_id, runtime.instance_agent_id());
    assert_eq!(
        scheduling.scope().identity_incarnation,
        root.token.identity_incarnation
    );
    assert_eq!(scheduling.coverage().revision, before.1);
    assert_eq!(root.state.as_ref(), &projection.agent.agent);
    let historical = runtime.acquire_timer_record_read(&timer.id).await?;
    assert_eq!(
        historical
            .record()?
            .context("cancelled Timer history missing")?
            .status,
        TimerStatus::Cancelled
    );
    assert_eq!(
        sql_snapshot()?,
        before,
        "state query must not rerun original Timer cancellation"
    );
    drop((root, projection));
    drop(refresh);
    drop(run_loop);
    host.shutdown().await?;
    Ok(())
}

fn calendar_edges() -> Vec<DateTime<Utc>> {
    let mut values = vec![DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC];
    for year in [
        -262143, -100000, -99999, -10000, -9999, -1000, -999, -1, 0, 1, 999, 1000, 9999, 10000,
        99999, 100000, 262142,
    ] {
        for (month, day) in [(1, 1), (12, 31)] {
            values.push(
                NaiveDate::from_ymd_opt(year, month, day)
                    .unwrap()
                    .and_hms_nano_opt(23, 59, 59, 999_999_999)
                    .unwrap()
                    .and_utc(),
            );
        }
    }
    for seconds in [-1, 0, 1, 1_483_228_799] {
        for nanos in [0, 1, 999_999, 1_000_000, 123_456_789, 999_999_999] {
            values.push(DateTime::from_timestamp(seconds, nanos).unwrap());
        }
    }
    for nanos in [1_000_000_000, 1_000_999_999, 1_999_999_999] {
        values.push(DateTime::from_timestamp(1_483_228_799, nanos).unwrap());
    }
    values
}

#[test]
fn stack_timestamp_matches_original_bytes_at_calendar_and_precision_edges() {
    let mut values = calendar_edges();
    // Deterministic dates between the extremes, not just four-digit years.
    for index in 0..1024 {
        let seconds = -8_000_000_000_000 + index * 15_625_000_000;
        let nanos = (index as u32).wrapping_mul(982_451_653) % 1_000_000_000;
        values.push(DateTime::from_timestamp(seconds, nanos).unwrap());
    }
    for value in values {
        let key = ColdTimestamp::new(value);
        assert_eq!(key.as_bytes(), timestamp(value).as_bytes(), "{value:?}");
        assert!(key.len <= 27);
    }
    for value in [DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC] {
        assert_eq!(ColdTimestamp::new(value).len, 27);
    }
    // The fixed writer rejects overflow without modifying its existing bytes.
    let mut key = ColdTimestamp::new(DateTime::<Utc>::MAX_UTC);
    let before = key.bytes;
    assert!(std::fmt::Write::write_str(&mut key, "x").is_err());
    assert_eq!(key.bytes, before);
    assert_eq!(key.len, 27);
}

#[test]
fn stack_comparison_preserves_text_order_millisecond_ties_and_leap_seconds() {
    let values = calendar_edges();
    for a in &values {
        for b in &values {
            assert_eq!(
                compare_cold_timestamps(*a, *b),
                timestamp(*a).cmp(&timestamp(*b)),
                "{a:?} / {b:?}"
            );
        }
    }
    let early = DateTime::from_timestamp(-1, 1).unwrap();
    let late = DateTime::from_timestamp(-1, 999_999).unwrap();
    assert!(early < late);
    assert_eq!(
        compare_cold_timestamps(early, late),
        std::cmp::Ordering::Equal
    );
    let four_digit = Utc.with_ymd_and_hms(9999, 12, 31, 23, 59, 59).unwrap();
    let expanded = Utc.with_ymd_and_hms(10000, 1, 1, 0, 0, 0).unwrap();
    assert!(four_digit < expanded);
    assert_eq!(
        compare_cold_timestamps(four_digit, expanded),
        std::cmp::Ordering::Greater
    );
    let leap = DateTime::from_timestamp(1_483_228_799, 1_123_456_789).unwrap();
    assert_eq!(
        ColdTimestamp::new(leap).as_bytes(),
        b"2016-12-31T23:59:60.123Z"
    );
}

// Projection boundary tests revived from the deleted
// `scheduling_output_timestamp_tests.rs` (#6165). Expected IDs and orders are
// worked out by hand from the visible projection contract, never by re-running
// the sort or by copying the production comparator.

use crate::runtime::resident_input_evidence::InputEvidenceScope;
use crate::runtime::resident_scheduling::{
    QualifiedSchedulingFact, SchedulingCoverage, SchedulingHistory, SchedulingLocator,
};

/// Fixed Scheduling capture used by the projection boundary tests.
///
/// Timers (all `Completed` so only the history window exposes them):
/// - `t-d`: updated 1970-01-01T00:16:42.000Z
/// - `t-a`: updated 1970-01-01T00:16:41.000Z + 100ns (same cold millis as `t-b`)
/// - `t-b`: updated 1970-01-01T00:16:41.000Z + 500ns (same cold millis as `t-a`)
/// - `t-c`: created 1970-01-01T00:16:40.000Z, updated 1970-01-01T00:16:43.000Z
///
/// Triggers:
/// - `g-d`: created 1970-01-01T00:16:42.000Z
/// - `g-b`: created 1970-01-01T00:16:41.000Z + 500ns
/// - `g-a`: created 1970-01-01T00:16:41.000Z (same cold millis as `g-b`)
///
/// The sub-millisecond offsets keep loaded (nanosecond) order distinct from
/// cold (millisecond text) order within the tied millis.
fn fixed_projection_capture() -> CapturedScheduling {
    use std::collections::{BTreeMap, BTreeSet};

    let scope = InputEvidenceScope {
        agent_id: "scheduling-fixed".into(),
        identity_incarnation: 1,
    };
    let at = |seconds: i64, nanos: u32| DateTime::from_timestamp(seconds, nanos).unwrap();
    let base = 1_000i64;
    // Created / updated instants:
    // t-a created base+1, updated base+1.000000100  (nanos in the same milli)
    // t-b created base+1, updated base+1.000000500
    // t-c created base+0, updated base+3 (earliest created, latest updated)
    // t-d created base+2, updated base+2
    let timers = [
        ("t-a", at(base + 1, 0), at(base + 1, 100)),
        ("t-b", at(base + 1, 0), at(base + 1, 500)),
        ("t-c", at(base, 0), at(base + 3, 0)),
        ("t-d", at(base + 2, 0), at(base + 2, 0)),
    ];
    let triggers = [
        ("g-a", at(base + 1, 0)),
        ("g-b", at(base + 1, 500)),
        ("g-d", at(base + 2, 0)),
    ];

    let mut records = Vec::new();
    let active_timers = BTreeSet::new();
    let mut active_triggers = BTreeSet::new();
    let mut timer_history = BTreeSet::new();
    let mut trigger_history = BTreeSet::new();

    for (index, (id, created, updated)) in timers.into_iter().enumerate() {
        let key = SchedulingKey::new(SchedulingFamily::Timer, id);
        let fact = TimerRecord {
            paused_remaining_ms: None,
            schedule_generation: 0,
            calendar: None,
            id: id.into(),
            agent_id: scope.agent_id.clone(),
            created_at: created,
            duration_ms: 3_600_000,
            interval_ms: None,
            repeat: false,
            status: TimerStatus::Completed,
            content: holon_domain::TimerContent::default(),
            next_fire_at: None,
            last_fired_at: Some(updated),
            fire_count: 0,
        };
        records.push(Arc::new(QualifiedSchedulingFact {
            locator: SchedulingLocator {
                scope: scope.clone(),
                key: key.clone(),
                revision: 7,
                content_digest: format!("content-{index}"),
                projection_digest: format!("projection-{index}"),
            },
            fact: CanonicalSchedulingFact::Timer(fact),
            resident_bytes: 0,
        }));
        // History-only visibility: the projection still lists them because the
        // history window retains the keys.
        timer_history.insert(key);
    }
    for (index, (id, created)) in triggers.into_iter().enumerate() {
        let key = SchedulingKey::new(SchedulingFamily::ExternalTrigger, id);
        let fact = ExternalTriggerRecord {
            external_trigger_id: id.into(),
            target_agent_id: scope.agent_id.clone(),
            scope: ExternalTriggerScope::Agent,
            delivery_mode: CallbackDeliveryMode::WakeHint,
            token: None,
            token_hash: String::new(),
            status: ExternalTriggerStatus::Revoked,
            created_at: created,
            revoked_at: None,
            last_delivered_at: None,
            delivery_count: 0,
        };
        records.push(Arc::new(QualifiedSchedulingFact {
            locator: SchedulingLocator {
                scope: scope.clone(),
                key: key.clone(),
                revision: 7,
                content_digest: format!("tcontent-{index}"),
                projection_digest: format!("tprojection-{index}"),
            },
            fact: CanonicalSchedulingFact::ExternalTrigger(fact),
            resident_bytes: 0,
        }));
        active_triggers.insert(key.clone());
        trigger_history.insert(key);
    }
    records.sort_by(|a, b| a.locator.key.cmp(&b.locator.key));

    let history = BTreeMap::from([
        (
            SchedulingFamily::Timer,
            SchedulingHistory {
                keys: timer_history.iter().cloned().collect(),
                loaded_keys: timer_history.iter().cloned().collect(),
                is_exhaustive: true,
            },
        ),
        (
            SchedulingFamily::ExternalTrigger,
            SchedulingHistory {
                keys: trigger_history.iter().cloned().collect(),
                loaded_keys: trigger_history.iter().cloned().collect(),
                is_exhaustive: true,
            },
        ),
    ]);

    CapturedScheduling {
        scope: scope.clone(),
        revision: 7,
        coverage: SchedulingCoverage {
            revision: 7,
            active_timers_complete: true,
            pending_wakes_complete: true,
            active_triggers_complete: true,
            active_timers,
            pending_wakes: BTreeSet::new(),
            active_triggers,
            history,
            required_keys: BTreeSet::new(),
            observations: Vec::new(),
        },
        records,
    }
}

fn timer_ids(timers: &[TimerRecordLoan]) -> Vec<String> {
    timers.iter().map(|timer| timer.id.clone()).collect()
}

fn trigger_ids(triggers: &[ExternalTriggerRecordLoan]) -> Vec<String> {
    triggers
        .iter()
        .map(|trigger| trigger.external_trigger_id.clone())
        .collect()
}

/// AC1: loaded and cold projection entries expose different visible behavior
/// from the same fixed capture.
///
/// Derived by hand (see the fixture doc comment):
/// - loaded timers order by created_at desc, tie by id: `[t-d, t-a, t-b, t-c]`
/// - cold timers select by updated_millis desc, created_millis desc, tie by
///   id, then reverse: `[t-b, t-a, t-d, t-c]`
/// - loaded triggers order by created_at desc, tie by id: `[g-d, g-b, g-a]`
/// - cold triggers select by created_millis desc, tie by id: `[g-d, g-a, g-b]`
#[test]
fn loaded_and_cold_projection_orders_from_same_capture() -> Result<()> {
    let loaded = fixed_projection_capture();
    let (loaded_timers, loaded_triggers, _) = project_selected_scheduling_records(loaded, 4)?;
    assert_eq!(timer_ids(&loaded_timers), ["t-d", "t-a", "t-b", "t-c"]);
    assert_eq!(trigger_ids(&loaded_triggers), ["g-d", "g-b", "g-a"]);

    let cold = fixed_projection_capture();
    let (cold_timers, cold_triggers, _) = project_cold_scheduling_records(cold, 4)?;
    assert_eq!(timer_ids(&cold_timers), ["t-b", "t-a", "t-d", "t-c"]);
    assert_eq!(trigger_ids(&cold_triggers), ["g-d", "g-a", "g-b"]);
    Ok(())
}

/// AC1: a timer_limit of 0 still returns every visible trigger; a truncated
/// limit keeps the selected IDs in the same visible order.
#[test]
fn timer_limit_zero_keeps_triggers_and_truncation_keeps_selected_ids() -> Result<()> {
    // timer_limit = 0: no timers, all visible triggers remain in both entries.
    let loaded = fixed_projection_capture();
    let (timers, triggers, _) = project_selected_scheduling_records(loaded, 0)?;
    assert!(timers.is_empty());
    assert_eq!(trigger_ids(&triggers), ["g-d", "g-b", "g-a"]);

    let cold = fixed_projection_capture();
    let (timers, triggers, _) = project_cold_scheduling_records(cold, 0)?;
    assert!(timers.is_empty());
    assert_eq!(trigger_ids(&triggers), ["g-d", "g-a", "g-b"]);

    // Truncated timer_limit = 2 keeps the head of each order.
    let loaded = fixed_projection_capture();
    let (timers, triggers, _) = project_selected_scheduling_records(loaded, 2)?;
    assert_eq!(timer_ids(&timers), ["t-d", "t-a"]);
    assert_eq!(trigger_ids(&triggers), ["g-d", "g-b", "g-a"]);

    let cold = fixed_projection_capture();
    let (timers, triggers, _) = project_cold_scheduling_records(cold, 2)?;
    // Cold selection keeps the head of its updated-millis order, whose first
    // two are (t-c, t-d) because t-c is the latest updated, then reverses
    // the kept slice: [t-d, t-c].
    assert_eq!(timer_ids(&timers), ["t-d", "t-c"]);
    assert_eq!(trigger_ids(&triggers), ["g-d", "g-a", "g-b"]);
    Ok(())
}

/// AC2: a limit past the history window is rejected with `NeedsHistory`
/// before any projection work.
#[test]
fn timer_limit_past_history_window_needs_history() -> Result<()> {
    use crate::runtime::resident_scheduling::SCHEDULING_HISTORY_WINDOW;

    for limit in [1usize, 3, SCHEDULING_HISTORY_WINDOW] {
        let loaded = fixed_projection_capture();
        assert!(project_selected_scheduling_records(loaded, limit).is_ok());
        let cold = fixed_projection_capture();
        assert!(project_cold_scheduling_records(cold, limit).is_ok());
    }
    let over = SCHEDULING_HISTORY_WINDOW + 1;
    for project in [
        project_selected_scheduling_records as fn(CapturedScheduling, usize) -> _,
        project_cold_scheduling_records,
    ] {
        let selected = fixed_projection_capture();
        let error = project(selected, over)
            .err()
            .context("over-window limit must be rejected")?;
        assert!(
            matches!(
                error.downcast_ref::<SchedulingReadError>(),
                Some(SchedulingReadError::NeedsHistory)
            ),
            "{error:#}"
        );
    }
    Ok(())
}

/// AC3: an independent timer loan and trigger loan from one projection stay
/// readable and serializable after the owning vectors and material are gone.
/// Each loan alone must be the last holder of the shared source.
#[test]
fn loans_survive_released_vectors_and_material_and_can_be_last_holder() -> Result<()> {
    // Hold a weak reference to the projection's shared source so we can see it
    // released without requiring the resident domain's own records to drop.
    let selected = fixed_projection_capture();
    let (timers, triggers, material) = project_selected_scheduling_records(selected, 4)?;
    let source = Arc::downgrade(&material.source);
    let timer = timers[0].clone();
    let trigger = triggers[0].clone();
    drop(timers);
    drop(triggers);
    drop(material);

    // Both loans still read and serialize to their visible values.
    assert_eq!(timer.id, "t-d");
    assert_eq!(trigger.external_trigger_id, "g-d");
    let timer_wire = serde_json::to_value(&*timer)?;
    let trigger_wire = serde_json::to_value(&*trigger)?;
    assert_eq!(timer_wire["id"], "t-d");
    assert_eq!(trigger_wire["external_trigger_id"], "g-d");
    assert!(source.upgrade().is_some(), "loans keep the source alive");

    // Dropping the timer loan while the trigger loan remains is still served.
    drop(timer);
    assert!(source.upgrade().is_some());
    let trigger_wire = serde_json::to_value(&*trigger)?;
    assert_eq!(trigger_wire["external_trigger_id"], "g-d");

    // The trigger loan can be the last holder: its release frees the source.
    drop(trigger_wire);
    drop(trigger);
    assert!(source.upgrade().is_none(), "last loan releases the source");

    // Symmetrically verify the timer loan alone as the last holder.
    let selected = fixed_projection_capture();
    let (timers, triggers, material) = project_cold_scheduling_records(selected, 2)?;
    let source = Arc::downgrade(&material.source);
    let timer = timers[0].clone();
    let trigger = triggers[0].clone();
    drop(timers);
    drop(triggers);
    drop(material);
    drop(trigger);
    let wire = serde_json::to_value(&*timer)?;
    assert_eq!(wire["id"], "t-d");
    drop(wire);
    drop(timer);
    assert!(
        source.upgrade().is_none(),
        "timer loan is last holder and releases the source"
    );
    Ok(())
}
