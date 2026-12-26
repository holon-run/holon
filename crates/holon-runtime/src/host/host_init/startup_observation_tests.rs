use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use anyhow::Result;

use super::*;
use crate::{
    daemon::prepare_runtime_before_server_observed_with_maintenance_lease,
    provider::StubProvider,
    runtime_db::RuntimeDbLock,
    startup::{ManualStartupClock, StartupObservation},
    types::{AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility},
};

use crate::runtime_db::tracing_test_support::run_tracing_test_in_child;

struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

impl Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn capture_tracing<T>(f: impl FnOnce() -> T) -> (T, String) {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let writer_buf = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || CaptureWriter(writer_buf.clone()))
        .finish();
    let result = tracing::subscriber::with_default(subscriber, f);
    let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    (result, logs)
}

fn test_config(home: &tempfile::TempDir) -> Result<AppConfig> {
    fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.workspace_dir = home.path().join("workspace");
    fs::create_dir_all(&config.workspace_dir)?;
    Ok(config)
}

fn find_line<'a>(logs: &'a str, phase: &str, state: &str) -> Option<&'a str> {
    logs.lines().find(|line| {
        line.contains(&format!("phase=\"{phase}\"")) && line.contains(&format!("state=\"{state}\""))
    })
}

#[test]
fn storage_prepare_and_host_init_distinguish_call_sites_and_default_agent_execution() -> Result<()>
{
    if run_tracing_test_in_child()? {
        return Ok(());
    }

    let home = tempfile::tempdir()?;
    let config = test_config(&home)?;
    let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;

    // 1. Fresh DB without default agent: schema_migrate runs, default_agent_prepare is unexecuted.
    let clock = ManualStartupClock::new();
    let events = Arc::new(Mutex::new(Vec::<(&'static str, &'static str)>::new()));
    let listener_clock = clock.clone();
    let listener_events = events.clone();
    let startup = StartupObservation::with_id("startup-fresh-db".into())
        .with_clock(clock.clone())
        .with_phase_listener(Arc::new(move |phase, state| {
            listener_events.lock().unwrap().push((phase, state));
            if state == "started" {
                let delta = match phase {
                    "storage_prepare" => 4,
                    "storage_prepare.db_open_lock" => 11,
                    "storage_prepare.schema_migrate" => 23,
                    "storage_prepare.legacy_dispatch_backfill" => 5,
                    "storage_prepare.metadata_compat" => 7,
                    "storage_prepare.observer_verify" => 3,
                    "storage_prepare.protection_init" => 2,
                    _ => 0,
                };
                listener_clock.advance_ms(delta);
            }
        }));

    let (res, fresh_logs) = capture_tracing(|| {
        prepare_runtime_before_server_observed_with_maintenance_lease(&config, &startup, &lease)
    });
    res?;

    let storage_counters =
        find_line(&fresh_logs, "storage_prepare", "counters").expect("storage_prepare counters");
    assert!(
        storage_counters.contains("elapsed_ms=55")
            && storage_counters.contains("attributed_ms=51")
            && storage_counters.contains("unattributed_ms=4")
            && storage_counters.contains("failed=0"),
        "{storage_counters}"
    );
    let schema_counters = find_line(&fresh_logs, "storage_prepare.schema_migrate", "counters")
        .expect("schema_migrate counters");
    assert!(
        schema_counters.contains("elapsed_ms=23")
            && schema_counters.contains("skipped=0")
            && !schema_counters.contains("candidates=0"),
        "{schema_counters}"
    );
    assert!(
            find_line(&fresh_logs, "storage_prepare.default_agent_prepare", "started").is_none(),
            "fresh install without default agent must leave default_agent_prepare unexecuted:\n{fresh_logs}"
        );
    let recorded = events.lock().unwrap().clone();
    let started_phases: Vec<&'static str> = recorded
        .iter()
        .filter_map(|(phase, state)| (*state == "started").then_some(*phase))
        .collect();
    assert_eq!(
        started_phases,
        vec![
            "storage_prepare",
            "storage_prepare.db_open_lock",
            "storage_prepare.schema_migrate",
            "storage_prepare.legacy_dispatch_backfill",
            "storage_prepare.metadata_compat",
            "storage_prepare.observer_verify",
            "storage_prepare.protection_init",
        ]
    );

    // 2. Reopen with no migration and frozen 0ms clock: executed phases report elapsed_ms=0,
    // schema_migrate reports skipped=1, and default_agent_prepare remains unexecuted.
    let frozen_startup =
        StartupObservation::with_id("startup-noop-db".into()).with_clock(ManualStartupClock::new());
    let (res, noop_logs) = capture_tracing(|| {
        prepare_runtime_before_server_observed_with_maintenance_lease(
            &config,
            &frozen_startup,
            &lease,
        )
    });
    res?;
    for phase in [
        "storage_prepare.db_open_lock",
        "storage_prepare.schema_migrate",
        "storage_prepare.legacy_dispatch_backfill",
        "storage_prepare.metadata_compat",
        "storage_prepare.observer_verify",
        "storage_prepare.protection_init",
    ] {
        let line = find_line(&noop_logs, phase, "finished")
            .unwrap_or_else(|| panic!("missing finished for {phase}:\n{noop_logs}"));
        assert!(
            line.contains("outcome=\"ok\"") && line.contains("elapsed_ms=0"),
            "{line}"
        );
    }
    let noop_schema = find_line(&noop_logs, "storage_prepare.schema_migrate", "counters")
        .expect("noop schema counters");
    assert!(
        noop_schema.contains("candidates=0") && noop_schema.contains("skipped=1"),
        "{noop_schema}"
    );
    assert!(
        !noop_logs.contains("runtime schema backup timings")
            && !noop_logs.contains("finished runtime database migration"),
        "no-migration path must not run backup or migrations:\n{noop_logs}"
    );
    assert!(
        find_line(
            &noop_logs,
            "storage_prepare.default_agent_prepare",
            "started"
        )
        .is_none(),
        "{noop_logs}"
    );

    // 3. Seed a default agent identity, then run storage_prepare and host_init under one startup_id.
    {
        let db =
            RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())?;
        let identity = AgentIdentityRecord::new(
            &config.default_agent_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.agent_identities()
            .create_with_relations(&identity, &Default::default())?;
    }

    let shared_clock = ManualStartupClock::new();
    let shared_listener_clock = shared_clock.clone();
    let shared_startup = StartupObservation::with_id("startup-shared-boot".into())
        .with_clock(shared_clock)
        .with_phase_listener(Arc::new(move |phase, state| {
            if state == "started" {
                let delta = match phase {
                    "storage_prepare.default_agent_prepare" => 13,
                    "host_init" => 2,
                    "host_init.db_open_lock" => 6,
                    "host_init.schema_migrate" => 1,
                    "host_init.legacy_dispatch_backfill" => 2,
                    "host_init.metadata_compat" => 3,
                    "host_init.observer_verify" => 4,
                    "host_init.protection_init" => 5,
                    _ => 0,
                };
                shared_listener_clock.advance_ms(delta);
            }
        }));
    let (prep_res, prep_logs) = capture_tracing(|| {
        prepare_runtime_before_server_observed_with_maintenance_lease(
            &config,
            &shared_startup,
            &lease,
        )
    });
    prep_res?;
    let default_prep = find_line(
        &prep_logs,
        "storage_prepare.default_agent_prepare",
        "finished",
    )
    .expect("default_agent_prepare executed");
    assert!(
        default_prep.contains("startup_id=startup-shared-boot")
            && default_prep.contains("outcome=\"ok\"")
            && default_prep.contains("elapsed_ms=13"),
        "{default_prep}"
    );
    assert!(
        !prep_logs
            .lines()
            .any(|line| { line.contains("holon::startup") && line.contains("agent_id=") }),
        "storage_prepare startup logs must not emit agent_id:\n{prep_logs}"
    );

    drop(lease);
    let (host_res, host_logs) = capture_tracing(|| {
        RuntimeHost::new_with_provider_for_daemon_startup(
            config.clone(),
            Arc::new(StubProvider::new("unused")),
            &shared_startup,
        )
    });
    let (_host, host_summary) = host_res?;
    assert_eq!(host_summary.elapsed_ms, 23);
    assert_eq!(host_summary.attributed_ms, 21);
    for phase in [
        "host_init.db_open_lock",
        "host_init.schema_migrate",
        "host_init.legacy_dispatch_backfill",
        "host_init.metadata_compat",
        "host_init.observer_verify",
        "host_init.protection_init",
    ] {
        let line = find_line(&host_logs, phase, "finished")
            .unwrap_or_else(|| panic!("missing {phase}:\n{host_logs}"));
        assert!(
            line.contains("startup_id=startup-shared-boot") && line.contains("outcome=\"ok\""),
            "{line}"
        );
    }
    assert!(
        !host_logs.contains("default_agent_prepare") && !host_logs.contains("storage_prepare."),
        "host_init must use host_init.* phases only:\n{host_logs}"
    );
    assert!(
        !host_logs
            .lines()
            .any(|line| { line.contains("holon::startup") && line.contains("agent_id=") }),
        "host_init startup logs must not emit agent_id:\n{host_logs}"
    );
    Ok(())
}

#[test]
fn storage_prepare_migration_needed_reuses_backup_and_migration_timings_without_double_counting(
) -> Result<()> {
    if run_tracing_test_in_child()? {
        return Ok(());
    }

    let home = tempfile::tempdir()?;
    let config = test_config(&home)?;
    // Seed a prior schema whose upgrade spans an incompatible migration so
    // reopening triggers a real cross-version backup + migration run.
    let latest_version = crate::runtime_db::migrations::max_known_migration_version();
    let expected_candidates = {
        if let Some(parent) = config.runtime_db_path().parent() {
            fs::create_dir_all(parent)?;
        }
        let mut conn = rusqlite::Connection::open(config.runtime_db_path())?;
        let (_base_version, pending_migrations) =
            crate::runtime_db::migrations::create_backup_required_schema_fixture(&mut conn)?;
        pending_migrations
    };

    let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
    let clock = ManualStartupClock::new();
    let listener_clock = clock.clone();
    let startup = StartupObservation::with_id("startup-upgrade".into())
        .with_clock(clock)
        .with_phase_listener(Arc::new(move |phase, state| {
            if state == "started" {
                let delta = match phase {
                    "storage_prepare" => 3,
                    "storage_prepare.db_open_lock" => 4,
                    "storage_prepare.schema_migrate" => 30,
                    "storage_prepare.legacy_dispatch_backfill" => 2,
                    "storage_prepare.metadata_compat" => 5,
                    "storage_prepare.observer_verify" => 6,
                    "storage_prepare.protection_init" => 1,
                    _ => 0,
                };
                listener_clock.advance_ms(delta);
            }
        }));

    let (res, logs) = capture_tracing(|| {
        prepare_runtime_before_server_observed_with_maintenance_lease(&config, &startup, &lease)
    });
    res?;

    assert!(
        logs.contains("runtime schema backup timings"),
        "cross-version upgrade must emit existing backup timing log:\n{logs}"
    );
    assert!(
        logs.contains("finished runtime database migration")
            && logs.contains(&format!("migration_version={latest_version}")),
        "cross-version upgrade must emit existing migration timing log:\n{logs}"
    );
    let schema_counters = find_line(&logs, "storage_prepare.schema_migrate", "counters")
        .expect("schema_migrate counters");
    assert!(
        schema_counters.contains("elapsed_ms=30")
            && schema_counters.contains(&format!("candidates={expected_candidates}"))
            && schema_counters.contains("skipped=0")
            && schema_counters.contains("failed=0"),
        "{schema_counters}"
    );
    // Parent attributes the 6 child steps exactly once (4+30+2+5+6+1 = 48); backup and
    // migration timings are not double-counted.
    let parent_counters =
        find_line(&logs, "storage_prepare", "counters").expect("storage_prepare counters");
    assert!(
        parent_counters.contains("elapsed_ms=51")
            && parent_counters.contains("attributed_ms=48")
            && parent_counters.contains("unattributed_ms=3"),
        "{parent_counters}"
    );
    Ok(())
}

#[test]
fn storage_prepare_injected_failures_locate_failing_step_and_skip_subsequent_steps() -> Result<()> {
    if run_tracing_test_in_child()? {
        return Ok(());
    }

    // Case 1: migration failure (schema_migrations name mismatch on v138).
    {
        let home = tempfile::tempdir()?;
        let config = test_config(&home)?;
        {
            let db = RuntimeDb::open_and_migrate(
                config.runtime_db_path(),
                config.runtime_db_lock_path(),
            )?;
            db.connection()?.execute(
                    "UPDATE schema_migrations SET name = 'corrupted_migration_name' WHERE version = 138",
                    [],
                )?;
        }
        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let startup = StartupObservation::with_id("startup-fail-migrate".into())
            .with_clock(ManualStartupClock::new());
        let (res, logs) = capture_tracing(|| {
            prepare_runtime_before_server_observed_with_maintenance_lease(&config, &startup, &lease)
        });
        assert!(res.is_err(), "corrupted migration name must fail");

        let open_finished = find_line(&logs, "storage_prepare.db_open_lock", "finished")
            .expect("db_open_lock finished");
        assert!(open_finished.contains("outcome=\"ok\""), "{open_finished}");

        let schema_finished = find_line(&logs, "storage_prepare.schema_migrate", "finished")
            .expect("schema_migrate finished");
        assert!(
            schema_finished.contains("outcome=\"error\"")
                && schema_finished.contains("error_class=\"storage_prepare.schema_migrate\""),
            "{schema_finished}"
        );
        let schema_counters = find_line(&logs, "storage_prepare.schema_migrate", "counters")
            .expect("schema_migrate counters");
        assert!(schema_counters.contains("failed=1"), "{schema_counters}");

        for skipped_phase in [
            "storage_prepare.legacy_dispatch_backfill",
            "storage_prepare.metadata_compat",
            "storage_prepare.observer_verify",
            "storage_prepare.protection_init",
            "storage_prepare.default_agent_prepare",
        ] {
            assert!(
                find_line(&logs, skipped_phase, "started").is_none(),
                "{skipped_phase} must remain unexecuted after schema_migrate failure:\n{logs}"
            );
        }
        let parent_finished =
            find_line(&logs, "storage_prepare", "finished").expect("storage_prepare finished");
        assert!(
            parent_finished.contains("outcome=\"error\""),
            "{parent_finished}"
        );
    }

    // Case 2: observer_verify failure (invalid visibility_policy_generation metadata).
    {
        let home = tempfile::tempdir()?;
        let config = test_config(&home)?;
        {
            let db = RuntimeDb::open_and_migrate(
                config.runtime_db_path(),
                config.runtime_db_lock_path(),
            )?;
            db.connection()?.execute(
                    "UPDATE runtime_metadata SET value = 'not-a-u64' WHERE key = 'visibility_policy_generation'",
                    [],
                )?;
        }
        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let startup = StartupObservation::with_id("startup-fail-observer".into())
            .with_clock(ManualStartupClock::new());
        let (res, logs) = capture_tracing(|| {
            prepare_runtime_before_server_observed_with_maintenance_lease(&config, &startup, &lease)
        });
        assert!(
            res.is_err(),
            "corrupted policy generation must fail observer_verify"
        );

        for ok_phase in [
            "storage_prepare.db_open_lock",
            "storage_prepare.schema_migrate",
            "storage_prepare.legacy_dispatch_backfill",
            "storage_prepare.metadata_compat",
        ] {
            let line = find_line(&logs, ok_phase, "finished")
                .unwrap_or_else(|| panic!("missing {ok_phase}:\n{logs}"));
            assert!(line.contains("outcome=\"ok\""), "{line}");
        }
        let observer_finished = find_line(&logs, "storage_prepare.observer_verify", "finished")
            .expect("observer_verify finished");
        assert!(
            observer_finished.contains("outcome=\"error\"")
                && observer_finished.contains("error_class=\"storage_prepare.observer_verify\""),
            "{observer_finished}"
        );
        for skipped_phase in [
            "storage_prepare.protection_init",
            "storage_prepare.default_agent_prepare",
        ] {
            assert!(
                find_line(&logs, skipped_phase, "started").is_none(),
                "{skipped_phase} must remain unexecuted after observer_verify failure:\n{logs}"
            );
        }
        let parent_counters =
            find_line(&logs, "storage_prepare", "counters").expect("storage_prepare counters");
        assert!(parent_counters.contains("failed=1"), "{parent_counters}");
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn storage_prepare_deferrable_default_agent_failure_records_child_error_and_allows_activation(
) -> Result<()> {
    if run_tracing_test_in_child()? {
        return Ok(());
    }

    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    use crate::runtime_db::{
        evidence::append_message_tx,
        input_evidence_snapshot::{register_committed_input_evidence_tx, CanonicalInputEvidence},
        repositories::upsert_turn_record_tx,
    };
    use crate::types::{
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        TurnRecord, TurnTerminalKind, TurnTerminalSummary, TurnTriggerSummary,
    };

    let home = tempfile::tempdir()?;
    let config = test_config(&home)?;
    let default_agent = config.default_agent_id.clone();

    // Seed a healthy peer and a default agent whose committed turn references a deleted input
    // message (a certified deferrable StrictInputEvidenceReferenceMissing failure).
    let incarnation = {
        let db =
            RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())?;
        for agent_id in ["a-healthy", default_agent.as_str()] {
            let identity = AgentIdentityRecord::new(
                agent_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            db.agent_identities()
                .create_with_relations(&identity, &Default::default())?;
        }
        let incarnation = db
            .agent_identities()
            .latest(&default_agent)?
            .expect("default agent identity")
            .incarnation;
        let scope = InputEvidenceScope {
            agent_id: default_agent.clone(),
            identity_incarnation: incarnation,
        };
        let source = MessageEnvelope::new(
            default_agent.clone(),
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "original input".into(),
            },
        );
        db.transaction(|tx| {
            let (source, _) = append_message_tx(tx, &source)?;
            let mut turn = TurnRecord::new(&default_agent, "turn-deferrable-default", 1);
            turn.trigger = Some(TurnTriggerSummary::from_message(&source));
            turn.input_message_ids = vec![source.id.clone()];
            turn.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Completed,
                reason: None,
                no_brief_reason: None,
                completed_at: chrono::Utc::now(),
                duration_ms: 1,
            });
            upsert_turn_record_tx(tx, &turn)?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[
                    CanonicalInputEvidence::Message(source.clone()),
                    CanonicalInputEvidence::Turn(turn),
                ],
            )?;
            Ok(())
        })?;
        db.connection()?.execute(
            "DELETE FROM messages WHERE agent_id = ?1 AND evidence_id = ?2",
            rusqlite::params![default_agent, source.id],
        )?;
        incarnation
    };

    let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
    let clock = ManualStartupClock::new();
    let listener_clock = clock.clone();
    let startup = StartupObservation::with_id("startup-defer-default".into())
        .with_clock(clock)
        .with_phase_listener(Arc::new(move |phase, state| {
            if state == "started" {
                let delta = match phase {
                    "storage_prepare.db_open_lock" => 3,
                    "storage_prepare.schema_migrate" => 5,
                    "storage_prepare.default_agent_prepare" => 17,
                    _ => 0,
                };
                listener_clock.advance_ms(delta);
            }
        }));

    let (res, logs) = capture_tracing(|| {
        prepare_runtime_before_server_observed_with_maintenance_lease(&config, &startup, &lease)
    });
    res?;

    assert!(
        logs.contains("deferred to default_activation"),
        "deferrable failure must still defer to default_activation:\n{logs}"
    );
    let child_finished = find_line(&logs, "storage_prepare.default_agent_prepare", "finished")
        .expect("default_agent_prepare finished");
    assert!(
        child_finished.contains("outcome=\"error\"")
            && child_finished.contains("error_class=\"storage_prepare.default_agent_prepare\"")
            && child_finished.contains("elapsed_ms=17"),
        "deferrable child failure must not be recorded as ok:\n{child_finished}"
    );
    let parent_finished =
        find_line(&logs, "storage_prepare", "finished").expect("storage_prepare finished");
    assert!(
        parent_finished.contains("outcome=\"ok\""),
        "parent storage_prepare must remain ok when failure is deferred:\n{parent_finished}"
    );
    let parent_counters =
        find_line(&logs, "storage_prepare", "counters").expect("storage_prepare counters");
    assert!(
            parent_counters.contains("failed=1")
                && parent_counters.contains("skipped=1")
                && parent_counters.contains("attributed_ms=25"),
            "parent counters must count the child failure once without counting it as skipped:\n{parent_counters}"
        );

    // Subsequent host_init and default_activation must still take over cleanly: isolate the
    // broken default agent and keep healthy peers serving.
    drop(lease);
    let (host, _host_summary) = RuntimeHost::new_with_provider_for_daemon_startup(
        config,
        Arc::new(StubProvider::new("done")),
        &startup,
    )?;
    host.begin_quarantine_report(&startup).await;
    let (_, dispatch) = host.recover_startup_deferred_observed(&startup).await?;
    host.prepare_default_runtime_for_serve_observed(&startup)
        .await?;
    assert!(host.try_get_loaded_runtime(&default_agent).await.is_none());
    assert!(host.agent_is_quarantined(&default_agent, incarnation).await);
    // The host remains healthy and able to activate peer agents.
    host.activate_agent("a-healthy", RuntimeActivationReason::AgentLifecycle)
        .await?;
    assert!(host.try_get_loaded_runtime("a-healthy").await.is_some());
    dispatch.release();
    host.shutdown().await?;
    Ok(())
}

#[test]
fn storage_prepare_missing_intermediate_migration_at_current_head_is_not_reported_skipped(
) -> Result<()> {
    if run_tracing_test_in_child()? {
        return Ok(());
    }

    let home = tempfile::tempdir()?;
    let config = test_config(&home)?;
    // Seed a DB at the highest migration version, then remove intermediate migration v92
    // (and its tables) while leaving the highest ledger version intact.
    {
        let db =
            RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())?;
        let conn = db.connection()?;
        conn.execute_batch(
            "DROP TABLE source_revision_repair_block_publications;
                 DROP TABLE source_revision_repair_block_sources;
                 DROP TABLE source_revision_repair_blocks;
                 DELETE FROM schema_migrations WHERE version = 92;",
        )?;
        let max_ver: i64 =
            conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })?;
        assert_eq!(
            max_ver,
            holon_storage::migrations::max_known_migration_version()
        );
    }

    let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
    let clock = ManualStartupClock::new();
    let listener_clock = clock.clone();
    let startup = StartupObservation::with_id("startup-gap-migration".into())
        .with_clock(clock)
        .with_phase_listener(Arc::new(move |phase, state| {
            if state == "started" && phase == "storage_prepare.schema_migrate" {
                listener_clock.advance_ms(14);
            }
        }));

    let (res, logs) = capture_tracing(|| {
        prepare_runtime_before_server_observed_with_maintenance_lease(&config, &startup, &lease)
    });
    res?;

    assert!(
        logs.contains("finished runtime database migration")
            && logs.contains("migration_version=92"),
        "missing intermediate migration v92 must actually be applied:\n{logs}"
    );
    let schema_counters = find_line(&logs, "storage_prepare.schema_migrate", "counters")
        .expect("schema_migrate counters");
    assert!(
        schema_counters.contains("elapsed_ms=14")
            && schema_counters.contains("candidates=1")
            && schema_counters.contains("skipped=0")
            && schema_counters.contains("failed=0"),
        "missing intermediate migration must not be misreported as skipped:\n{schema_counters}"
    );
    Ok(())
}

fn count_phase_matches(logs: &str, phase: &str, state: &str) -> usize {
    logs.lines()
        .filter(|line| {
            line.contains(&format!("phase=\"{phase}\""))
                && line.contains(&format!("state=\"{state}\""))
        })
        .count()
}

fn assert_no_host_init_db_open_phases(logs: &str) {
    for phase in [
        "host_init.db_open_lock",
        "host_init.schema_migrate",
        "host_init.legacy_dispatch_backfill",
        "host_init.metadata_compat",
        "host_init.observer_verify",
        "host_init.protection_init",
    ] {
        assert_eq!(
            count_phase_matches(logs, phase, "started"),
            0,
            "{phase} must not execute when reusing PreparedRuntimeStorage:\n{logs}"
        );
    }
    assert_eq!(
            logs.matches("runtime db reader pool limits initialized")
                .count(),
            0,
            "host_init must not re-initialize reader pools when reusing PreparedRuntimeStorage:\n{logs}"
        );
}

#[tokio::test(flavor = "current_thread")]
async fn prepared_storage_handoff_reuses_runtime_db_across_fresh_current_and_upgrade_paths(
) -> Result<()> {
    use crate::daemon::prepare_runtime_before_server_for_handoff_observed;
    use crate::runtime_db::{RuntimeDbProtectionState, RuntimeDbReaderConfig};

    if crate::runtime_db::tracing_test_support::run_tracing_test_in_child()? {
        return Ok(());
    }

    let home = tempfile::tempdir()?;
    fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"},"runtime":{"db_readers":{"ordinary_max_connections":12,"preparation_max_connections":3}}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.workspace_dir = home.path().join("workspace");
    fs::create_dir_all(&config.workspace_dir)?;
    let expected_readers = RuntimeDbReaderConfig::new(12, 3)?;

    // 1. Fresh database creation: 1 storage_prepare open, 0 host_init opens, 0 backups.
    {
        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        assert!(
            RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()).is_err(),
            "maintenance lease must exclude concurrent writers before preparation"
        );
        let startup = StartupObservation::with_id("startup-handoff-fresh".into());
        let (prep_res, prep_logs) = capture_tracing(|| {
            prepare_runtime_before_server_for_handoff_observed(&config, &startup, lease)
        });
        let prepared = prep_res?;
        assert_eq!(
            count_phase_matches(&prep_logs, "storage_prepare.db_open_lock", "finished"),
            1
        );
        assert_eq!(
            count_phase_matches(&prep_logs, "storage_prepare.protection_init", "finished"),
            1
        );
        assert_eq!(
            prep_logs
                .matches("runtime db reader pool limits initialized")
                .count(),
            1
        );
        assert_eq!(
            prep_logs.matches("runtime schema backup timings").count(),
            0,
            "fresh DB creation must not create an upgrade backup:\n{prep_logs}"
        );
        // Maintenance lease stays held across handoff; migration lock is NOT held persistently.
        assert!(
            RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()).is_err(),
            "maintenance lease must stay held during handoff"
        );
        assert!(
            RuntimeDbLock::try_lock(config.runtime_db_lock_path()).is_ok(),
            "migration lock must not be extended into a permanent daemon lock"
        );
        let prepared_db = prepared.runtime_db_for_tests().clone();
        assert_eq!(prepared.reader_config(), expected_readers);

        let (host_res, host_logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup,
                prepared,
            )
        });
        let (host, _) = host_res?;
        assert_no_host_init_db_open_phases(&host_logs);
        assert!(
            host.runtime_db().writer_state_ptr_eq(&prepared_db),
            "host must reuse the exact prepared RuntimeDb writer"
        );
        assert!(
            host.runtime_db().reader_pools_ptr_eq(&prepared_db),
            "host must reuse the exact prepared ordinary and preparation reader pools"
        );
        assert_eq!(host.runtime_db().ordinary_reader_capacity(), 12);
        assert_eq!(host.runtime_db().preparation_reader_capacity(), 3);
        #[cfg(target_os = "linux")]
        assert_eq!(
            host.runtime_db().protection_status().state,
            RuntimeDbProtectionState::Protected
        );
        assert!(
            RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()).is_err(),
            "maintenance lease must stay held after Host adoption"
        );
        // Attempting to install a second lease into the same Host must fail.
        let other_home = tempfile::tempdir()?;
        let other_lease = RuntimeDbLock::try_lock(other_home.path().join("other.lock"))?;
        assert!(host
            .adopt_runtime_db_maintenance_lease(other_lease)
            .await
            .is_err());

        host.shutdown().await?;
        assert!(
            RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()).is_ok(),
            "maintenance lease must be released after Host shutdown"
        );
    }

    // Seed default agent for current-schema and upgrade paths.
    {
        let db =
            RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())?;
        let identity = AgentIdentityRecord::new(
            &config.default_agent_id,
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.agent_identities()
            .create_with_relations(&identity, &Default::default())?;
    }

    // 2. Current schema: 1 storage_prepare open (skipped migration, 0 backups, default agent prepared), 0 host_init opens.
    {
        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let startup = StartupObservation::with_id("startup-handoff-current".into());
        let (prep_res, prep_logs) = capture_tracing(|| {
            prepare_runtime_before_server_for_handoff_observed(&config, &startup, lease)
        });
        let prepared = prep_res?;
        assert_eq!(
            count_phase_matches(&prep_logs, "storage_prepare.db_open_lock", "finished"),
            1
        );
        assert_eq!(
            count_phase_matches(
                &prep_logs,
                "storage_prepare.default_agent_prepare",
                "finished"
            ),
            1
        );
        assert_eq!(
            prep_logs.matches("runtime schema backup timings").count(),
            0,
            "current schema must not create an upgrade backup:\n{prep_logs}"
        );
        assert_eq!(
            prep_logs
                .matches("finished runtime database migration")
                .count(),
            0
        );
        let prepared_db = prepared.runtime_db_for_tests().clone();
        let (host_res, host_logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup,
                prepared,
            )
        });
        let (host, _) = host_res?;
        assert_no_host_init_db_open_phases(&host_logs);
        assert!(host.runtime_db().writer_state_ptr_eq(&prepared_db));
        assert!(host.runtime_db().reader_pools_ptr_eq(&prepared_db));
        #[cfg(target_os = "linux")]
        assert_eq!(
            host.runtime_db().protection_status().state,
            RuntimeDbProtectionState::Protected
        );
        host.shutdown().await?;
    }

    // 3a. Compatible cross-version upgrade (`HEAD - 1` -> `HEAD`): 0 backups + 1 migration during storage_prepare, 0 host_init opens.
    {
        let compat_home = tempfile::tempdir()?;
        fs::write(
            compat_home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"},"runtime":{"db_readers":{"ordinary_max_connections":12,"preparation_max_connections":3}}}"#,
        )?;
        let mut config = AppConfig::load_with_home(Some(compat_home.path().to_path_buf()))?;
        config.workspace_dir = compat_home.path().join("workspace");
        fs::create_dir_all(&config.workspace_dir)?;
        {
            if let Some(parent) = config.runtime_db_path().parent() {
                fs::create_dir_all(parent)?;
            }
            let mut conn = rusqlite::Connection::open(config.runtime_db_path())?;
            crate::runtime_db::migrations::create_previous_schema_fixture(&mut conn)?;
        }
        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let startup = StartupObservation::with_id("startup-handoff-compat-upgrade".into());
        let (prep_res, prep_logs) = capture_tracing(|| {
            prepare_runtime_before_server_for_handoff_observed(&config, &startup, lease)
        });
        let prepared = prep_res?;
        assert_eq!(
            prep_logs.matches("runtime schema backup timings").count(),
            0,
            "backward-compatible upgrade must skip backup:\n{prep_logs}"
        );
        assert_eq!(
            prep_logs
                .matches("finished runtime database migration")
                .count(),
            1,
            "backward-compatible upgrade must apply latest migration once:\n{prep_logs}"
        );
        let (host_res, host_logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup,
                prepared,
            )
        });
        let (host, _) = host_res?;
        assert_no_host_init_db_open_phases(&host_logs);
        host.shutdown().await?;
    }

    // 3b. Backup-required cross-version upgrade: start from a prior schema spanning an incompatible migration -> exactly 1 backup + all pending migrations during storage_prepare, 0 host_init opens.
    {
        let upgrade_home = tempfile::tempdir()?;
        fs::write(
            upgrade_home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"},"runtime":{"db_readers":{"ordinary_max_connections":12,"preparation_max_connections":3}}}"#,
        )?;
        let mut config = AppConfig::load_with_home(Some(upgrade_home.path().to_path_buf()))?;
        config.workspace_dir = upgrade_home.path().join("workspace");
        fs::create_dir_all(&config.workspace_dir)?;
        let expected_migrations = {
            if let Some(parent) = config.runtime_db_path().parent() {
                fs::create_dir_all(parent)?;
            }
            let mut conn = rusqlite::Connection::open(config.runtime_db_path())?;
            let (_base_version, pending_migrations) =
                crate::runtime_db::migrations::create_backup_required_schema_fixture(&mut conn)?;
            pending_migrations
        };
        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let startup = StartupObservation::with_id("startup-handoff-upgrade".into());
        let (prep_res, prep_logs) = capture_tracing(|| {
            prepare_runtime_before_server_for_handoff_observed(&config, &startup, lease)
        });
        let prepared = prep_res?;
        assert_eq!(
            prep_logs.matches("runtime schema backup timings").count(),
            1,
            "cross-version upgrade must create and verify exactly one backup:\n{prep_logs}"
        );
        assert_eq!(
            prep_logs
                .matches("finished runtime database migration")
                .count(),
            expected_migrations,
            "cross-version upgrade must apply all pending migrations exactly once:\n{prep_logs}"
        );
        assert_eq!(
            prep_logs
                .matches("runtime db reader pool limits initialized")
                .count(),
            1
        );
        let prepared_db = prepared.runtime_db_for_tests().clone();
        let (host_res, host_logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup,
                prepared,
            )
        });
        let (host, _) = host_res?;
        assert_no_host_init_db_open_phases(&host_logs);
        assert_eq!(
            host_logs.matches("runtime schema backup timings").count(),
            0
        );
        assert_eq!(
            host_logs
                .matches("finished runtime database migration")
                .count(),
            0
        );
        assert!(host.runtime_db().writer_state_ptr_eq(&prepared_db));
        assert!(host.runtime_db().reader_pools_ptr_eq(&prepared_db));
        #[cfg(target_os = "linux")]
        assert_eq!(
            host.runtime_db().protection_status().state,
            RuntimeDbProtectionState::Protected
        );
        host.shutdown().await?;
    }
    Ok(())
}

#[test]
fn prepared_storage_handoff_rejects_mismatched_paths_lease_reader_config_and_quarantine(
) -> Result<()> {
    if run_tracing_test_in_child()? {
        return Ok(());
    }

    use crate::daemon::prepare_runtime_before_server_for_handoff_observed;

    let home_a = tempfile::tempdir()?;
    let config_a = test_config(&home_a)?;
    let home_b = tempfile::tempdir()?;
    let config_b = test_config(&home_b)?;

    // 1. Database path mismatch (prepared for home_a, handed to config_b): rejected, lease released, no fallback open.
    {
        let lease_a = RuntimeDbLock::try_lock(config_a.runtime_db_maintenance_lock_path())?;
        let startup = StartupObservation::with_id("startup-mismatch-db".into());
        let prepared =
            prepare_runtime_before_server_for_handoff_observed(&config_a, &startup, lease_a)?;
        let (res, logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config_b.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup,
                prepared,
            )
        });
        let err = res.err().expect("db path mismatch must fail").to_string();
        assert!(
            err.contains("prepared runtime database path mismatch"),
            "{err}"
        );
        assert_no_host_init_db_open_phases(&logs);
        assert!(
            RuntimeDbLock::try_lock(config_a.runtime_db_maintenance_lock_path()).is_ok(),
            "rejected handoff must release maintenance lease"
        );
    }

    // 2. Migration lock path mismatch alone.
    {
        let lease_a = RuntimeDbLock::try_lock(config_a.runtime_db_maintenance_lock_path())?;
        let readers = config_a.stored_config.runtime.db_readers.resolve()?;
        let db_wrong_lock = RuntimeDb::open_and_migrate_with_reader_config(
            config_a.runtime_db_path(),
            config_b.runtime_db_lock_path(),
            readers,
        )?;
        let prepared = PreparedRuntimeStorage::new(db_wrong_lock, lease_a, readers);
        let startup = StartupObservation::with_id("startup-mismatch-lock".into());
        let (res, logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config_a.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup,
                prepared,
            )
        });
        let err = res
            .err()
            .expect("migration lock path mismatch must fail")
            .to_string();
        assert!(
            err.contains("prepared runtime database lock path mismatch"),
            "{err}"
        );
        assert_no_host_init_db_open_phases(&logs);
        assert!(RuntimeDbLock::try_lock(config_a.runtime_db_maintenance_lock_path()).is_ok());
    }

    // 3. Maintenance lease path mismatch alone.
    {
        let lease_b = RuntimeDbLock::try_lock(config_b.runtime_db_maintenance_lock_path())?;
        let readers = config_a.stored_config.runtime.db_readers.resolve()?;
        let db_a = RuntimeDb::open_and_migrate_with_reader_config(
            config_a.runtime_db_path(),
            config_a.runtime_db_lock_path(),
            readers,
        )?;
        let prepared = PreparedRuntimeStorage::new(db_a, lease_b, readers);
        let startup = StartupObservation::with_id("startup-mismatch-lease".into());
        let (res, logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config_a.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup,
                prepared,
            )
        });
        let err = res
            .err()
            .expect("maintenance lease path mismatch must fail")
            .to_string();
        assert!(
            err.contains("runtime maintenance lease path mismatch"),
            "{err}"
        );
        assert_no_host_init_db_open_phases(&logs);
        assert!(RuntimeDbLock::try_lock(config_b.runtime_db_maintenance_lock_path()).is_ok());
    }

    // 4. Ordinary reader pool config mismatch alone.
    {
        let lease_a = RuntimeDbLock::try_lock(config_a.runtime_db_maintenance_lock_path())?;
        let startup = StartupObservation::with_id("startup-mismatch-ordinary-readers".into());
        let prepared =
            prepare_runtime_before_server_for_handoff_observed(&config_a, &startup, lease_a)?;
        let mut config_changed = config_a.clone();
        config_changed
            .stored_config
            .runtime
            .db_readers
            .ordinary_max_connections = Some(8);
        let (res, logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config_changed,
                Arc::new(StubProvider::new("unused")),
                &startup,
                prepared,
            )
        });
        let err = res
            .err()
            .expect("ordinary reader config mismatch must fail")
            .to_string();
        assert!(
            err.contains("prepared runtime database reader pool config mismatch"),
            "{err}"
        );
        assert_no_host_init_db_open_phases(&logs);
        assert!(RuntimeDbLock::try_lock(config_a.runtime_db_maintenance_lock_path()).is_ok());
    }

    // 5. Preparation reader pool config mismatch alone.
    {
        let lease_a = RuntimeDbLock::try_lock(config_a.runtime_db_maintenance_lock_path())?;
        let startup = StartupObservation::with_id("startup-mismatch-prep-readers".into());
        let prepared =
            prepare_runtime_before_server_for_handoff_observed(&config_a, &startup, lease_a)?;
        let mut config_changed = config_a.clone();
        config_changed
            .stored_config
            .runtime
            .db_readers
            .preparation_max_connections = Some(2);
        let (res, logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config_changed,
                Arc::new(StubProvider::new("unused")),
                &startup,
                prepared,
            )
        });
        let err = res
            .err()
            .expect("preparation reader config mismatch must fail")
            .to_string();
        assert!(
            err.contains("prepared runtime database reader pool config mismatch"),
            "{err}"
        );
        assert_no_host_init_db_open_phases(&logs);
        assert!(RuntimeDbLock::try_lock(config_a.runtime_db_maintenance_lock_path()).is_ok());
    }

    // 6. Quarantined database / replaced file identity rejected at handoff without fallback open.
    #[cfg(unix)]
    {
        let home_q = tempfile::tempdir()?;
        let config_q = test_config(&home_q)?;
        let lease_q = RuntimeDbLock::try_lock(config_q.runtime_db_maintenance_lock_path())?;
        let startup = StartupObservation::with_id("startup-mismatch-quarantine".into());
        let prepared =
            prepare_runtime_before_server_for_handoff_observed(&config_q, &startup, lease_q)?;
        // Replace the underlying DB file inode between prepare and host_init to trigger protection failure.
        let replacement = config_q.runtime_db_path().with_extension("replacement");
        fs::copy(config_q.runtime_db_path(), &replacement)?;
        fs::rename(&replacement, config_q.runtime_db_path())?;

        let (res, logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config_q.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup,
                prepared,
            )
        });
        assert!(
            res.is_err(),
            "replaced DB inode / broken protection must fail handoff validation"
        );
        assert_no_host_init_db_open_phases(&logs);
        assert!(RuntimeDbLock::try_lock(config_q.runtime_db_maintenance_lock_path()).is_ok());
    }

    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn prepared_storage_handoff_failure_releases_resources_and_allows_clean_restart() -> Result<()>
{
    if run_tracing_test_in_child()? {
        return Ok(());
    }

    use crate::daemon::prepare_runtime_before_server_for_handoff_observed;

    // Case A: backup verification failure aborts before upgrade and releases lease; clean restart upgrades once.
    {
        let home = tempfile::tempdir()?;
        let config = test_config(&home)?;
        let (base_version, expected_migrations, schema_before): (
            i64,
            usize,
            Vec<(String, String, Option<String>)>,
        ) = {
            if let Some(parent) = config.runtime_db_path().parent() {
                fs::create_dir_all(parent)?;
            }
            let mut conn = rusqlite::Connection::open(config.runtime_db_path())?;
            let (base_version, pending_migrations) =
                crate::runtime_db::migrations::create_backup_required_schema_fixture(&mut conn)?;
            let mut stmt =
                conn.prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            (base_version, pending_migrations, rows)
        };

        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let startup_fail = StartupObservation::with_id("startup-backup-verify-fail".into());
        let (prep_err, fail_logs) = {
            let _fault = holon_storage::maintenance::test_hooks::install(
                holon_storage::maintenance::test_hooks::Faults {
                    integrity_result: Some("corrupt page 1".into()),
                    ..Default::default()
                },
            );
            capture_tracing(|| {
                prepare_runtime_before_server_for_handoff_observed(&config, &startup_fail, lease)
            })
        };
        assert!(
            prep_err.is_err(),
            "failed backup verification must abort preparation"
        );
        assert_eq!(
            fail_logs
                .matches("finished runtime database migration")
                .count(),
            0,
            "backup verification failure must not apply migration:\n{fail_logs}"
        );
        assert!(
            RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()).is_ok(),
            "failed preparation must release maintenance lease"
        );
        // Verify failed preparation left the pre-upgrade schema intact without running latest migration.
        {
            let conn = rusqlite::Connection::open_with_flags(
                config.runtime_db_path(),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            let max_ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(max_ver, base_version);
            let mut stmt =
                conn.prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?;
            let schema_after: Vec<(String, String, Option<String>)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(schema_after, schema_before);
        }

        // Independent restart without fault succeeds cleanly with 1 backup, all pending migrations, 0 host_init DB opens.
        let lease_retry = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let startup_ok = StartupObservation::with_id("startup-backup-verify-retry".into());
        let (prep_res, prep_logs) = capture_tracing(|| {
            prepare_runtime_before_server_for_handoff_observed(&config, &startup_ok, lease_retry)
        });
        let prepared = prep_res?;
        assert_eq!(
            prep_logs.matches("runtime schema backup timings").count(),
            1
        );
        assert_eq!(
            prep_logs
                .matches("finished runtime database migration")
                .count(),
            expected_migrations
        );
        let (host_res, host_logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                config.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup_ok,
                prepared,
            )
        });
        let (host, _) = host_res?;
        assert_no_host_init_db_open_phases(&host_logs);
        host.shutdown().await?;
    }

    // Case B: Host construction fails after valid preparation (invalid provider config);
    // lease and DB are released without fallback reopen, and next independent restart succeeds.
    {
        let home = tempfile::tempdir()?;
        let mut bad_config = test_config(&home)?;
        bad_config.providers.clear();
        let lease = RuntimeDbLock::try_lock(bad_config.runtime_db_maintenance_lock_path())?;
        let startup = StartupObservation::with_id("startup-host-fail".into());
        let prepared =
            prepare_runtime_before_server_for_handoff_observed(&bad_config, &startup, lease)?;
        let (host_res, host_logs) = capture_tracing(|| {
            RuntimeHost::new_for_daemon_startup_with_prepared_storage(
                bad_config.clone(),
                &startup,
                prepared,
            )
        });
        assert!(
            host_res.is_err(),
            "invalid provider config must fail host_init"
        );
        assert_no_host_init_db_open_phases(&host_logs);
        let host_finished =
            find_line(&host_logs, "host_init", "finished").expect("host_init finished");
        assert!(
            host_finished.contains("outcome=\"error\""),
            "{host_finished}"
        );
        assert!(
            RuntimeDbLock::try_lock(bad_config.runtime_db_maintenance_lock_path()).is_ok(),
            "failed host construction must release the handed-off maintenance lease"
        );

        // Fresh independent restart with valid config acquires the lease and recovers cleanly from persisted DB.
        let good_config = test_config(&home)?;
        let lease_restart =
            RuntimeDbLock::try_lock(good_config.runtime_db_maintenance_lock_path())?;
        let startup_restart = StartupObservation::with_id("startup-host-restart".into());
        let prepared_restart = prepare_runtime_before_server_for_handoff_observed(
            &good_config,
            &startup_restart,
            lease_restart,
        )?;
        let (host_res, restart_logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
                good_config.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup_restart,
                prepared_restart,
            )
        });
        let (host, _) = host_res?;
        assert_no_host_init_db_open_phases(&restart_logs);
        host.shutdown().await?;
    }

    // Case C: Standalone Host construction without PreparedRuntimeStorage still performs full open & migrate.
    {
        let home = tempfile::tempdir()?;
        let config = test_config(&home)?;
        let startup = StartupObservation::with_id("startup-standalone".into());
        let (host_res, host_logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup(
                config.clone(),
                Arc::new(StubProvider::new("unused")),
                &startup,
            )
        });
        let (host, _) = host_res?;
        assert_eq!(
            count_phase_matches(&host_logs, "host_init.db_open_lock", "finished"),
            1
        );
        assert_eq!(
            count_phase_matches(&host_logs, "host_init.protection_init", "finished"),
            1
        );
        host.shutdown().await?;
    }

    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn prepared_storage_handoff_preserves_deferrable_default_agent_isolation() -> Result<()> {
    if run_tracing_test_in_child()? {
        return Ok(());
    }

    use crate::daemon::prepare_runtime_before_server_for_handoff_observed;
    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    use crate::runtime_db::{
        evidence::append_message_tx,
        input_evidence_snapshot::{register_committed_input_evidence_tx, CanonicalInputEvidence},
        repositories::upsert_turn_record_tx,
    };
    use crate::types::{
        AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        TurnRecord, TurnTerminalKind, TurnTerminalSummary, TurnTriggerSummary,
    };

    let home = tempfile::tempdir()?;
    let config = test_config(&home)?;
    let default_agent = config.default_agent_id.clone();

    let incarnation = {
        let db =
            RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())?;
        for agent_id in ["a-healthy", default_agent.as_str()] {
            let identity = AgentIdentityRecord::new(
                agent_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            db.agent_identities()
                .create_with_relations(&identity, &Default::default())?;
        }
        let incarnation = db
            .agent_identities()
            .latest(&default_agent)?
            .expect("default agent identity")
            .incarnation;
        let scope = InputEvidenceScope {
            agent_id: default_agent.clone(),
            identity_incarnation: incarnation,
        };
        let source = MessageEnvelope::new(
            default_agent.clone(),
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "original input".into(),
            },
        );
        db.transaction(|tx| {
            let (source, _) = append_message_tx(tx, &source)?;
            let mut turn = TurnRecord::new(&default_agent, "turn-handoff-defer", 1);
            turn.trigger = Some(TurnTriggerSummary::from_message(&source));
            turn.input_message_ids = vec![source.id.clone()];
            turn.terminal = Some(TurnTerminalSummary {
                kind: TurnTerminalKind::Completed,
                reason: None,
                no_brief_reason: None,
                completed_at: chrono::Utc::now(),
                duration_ms: 1,
            });
            upsert_turn_record_tx(tx, &turn)?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[
                    CanonicalInputEvidence::Message(source.clone()),
                    CanonicalInputEvidence::Turn(turn),
                ],
            )?;
            Ok(())
        })?;
        db.connection()?.execute(
            "DELETE FROM messages WHERE agent_id = ?1 AND evidence_id = ?2",
            rusqlite::params![default_agent, source.id],
        )?;
        incarnation
    };

    let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
    let startup = StartupObservation::with_id("startup-handoff-defer-default".into());
    let (prep_res, prep_logs) = capture_tracing(|| {
        prepare_runtime_before_server_for_handoff_observed(&config, &startup, lease)
    });
    let prepared = prep_res?;
    assert!(
        prep_logs.contains("deferred to default_activation"),
        "{prep_logs}"
    );

    let (host_res, host_logs) = capture_tracing(|| {
        RuntimeHost::new_with_provider_for_daemon_startup_with_prepared_storage(
            config,
            Arc::new(StubProvider::new("done")),
            &startup,
            prepared,
        )
    });
    let (host, _) = host_res?;
    assert_no_host_init_db_open_phases(&host_logs);
    host.begin_quarantine_report(&startup).await;
    let (_, dispatch) = host.recover_startup_deferred_observed(&startup).await?;
    host.prepare_default_runtime_for_serve_observed(&startup)
        .await?;
    assert!(host.try_get_loaded_runtime(&default_agent).await.is_none());
    assert!(host.agent_is_quarantined(&default_agent, incarnation).await);
    host.activate_agent("a-healthy", RuntimeActivationReason::AgentLifecycle)
        .await?;
    assert!(host.try_get_loaded_runtime("a-healthy").await.is_some());
    dispatch.release();
    host.shutdown().await?;
    Ok(())
}
