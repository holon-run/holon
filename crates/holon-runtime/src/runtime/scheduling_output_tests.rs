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
