use super::*;
use crate::migrations::ensure_migration_table;

fn legacy_prefix(start: i64, count: usize) -> Result<Connection> {
    let connection = Connection::open_in_memory()?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| (81..start).contains(&migration.version))
    {
        connection.execute(
            "INSERT INTO schema_migrations VALUES (?1,?2,'published-timestamp')",
            rusqlite::params![migration.version, migration.name],
        )?;
    }
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| {
            (FIRST_FEATURE_VERSION..=LAST_FEATURE_VERSION).contains(&migration.version)
        })
        .take(count)
    {
        connection.execute(
            "INSERT INTO schema_migrations VALUES (?1,?2,'original-timestamp')",
            rusqlite::params![
                migration.version - (FIRST_FEATURE_VERSION - start),
                migration.name
            ],
        )?;
    }
    Ok(connection)
}

fn history(connection: &Connection) -> Result<Vec<(i64, String, String)>> {
    let mut query = connection
        .prepare("SELECT version,name,applied_at FROM schema_migrations ORDER BY version")?;
    let rows = query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[test]
fn feature_history_every_prefix_preserves_names_timestamps_and_is_idempotent() -> Result<()> {
    for start in [81, 83, 89, 91] {
        for count in 0..=12 {
            let mut connection = legacy_prefix(start, count)?;
            let old = history(&connection)?;
            reconcile_feature_history(&mut connection)?;
            let expected: Vec<_> = old
                .into_iter()
                .map(|(version, name, at)| {
                    let version = if version >= start {
                        version + (FIRST_FEATURE_VERSION - start)
                    } else {
                        version
                    };
                    (version, name, at)
                })
                .collect();
            assert_eq!(history(&connection)?, expected);
            reconcile_feature_history(&mut connection)?;
            assert_eq!(history(&connection)?, expected);
        }
    }
    Ok(())
}

#[test]
fn feature_history_refuses_damaged_legacy_and_current_histories_without_changes() -> Result<()> {
    for start in [81, 83, 89, 91] {
        for damage in [
            format!("UPDATE schema_migrations SET name='agent_template_remote_source_retry_deadline' WHERE version={}", start + 1),
            format!("DELETE FROM schema_migrations WHERE version={}", start + 1),
            format!("DELETE FROM schema_migrations WHERE version={start}"),
            format!("DELETE FROM schema_migrations WHERE version<={}", start + 1),
            format!("INSERT INTO schema_migrations VALUES ({},'unknown','unrecognized')", start + 12),
            format!("UPDATE schema_migrations SET name='provider_candidate_payment_required' WHERE version={start}"),
            "UPDATE schema_migrations SET name='unknown' WHERE version=81".to_owned(),
            "DELETE FROM schema_migrations WHERE version=81".to_owned(),
        ] {
            let mut connection = legacy_prefix(start, 12)?;
            connection.execute_batch(&damage)?;
            let before = history(&connection)?;
            assert!(
                reconcile_feature_history(&mut connection).is_err(),
                "case=legacy start={start} damage={damage}"
            );
            assert_eq!(
                history(&connection)?,
                before,
                "case=legacy start={start} damage={damage}"
            );
        }
    }
    for damage in [
        "DELETE FROM schema_migrations WHERE version=85",
        "DELETE FROM schema_migrations WHERE version=91",
        "DELETE FROM schema_migrations WHERE version=96",
        "UPDATE schema_migrations SET name='episode_memory_results' WHERE version=90",
        "UPDATE schema_migrations SET name='unknown' WHERE version=98",
        "INSERT INTO schema_migrations VALUES (105,'original_current_read_qualification','unknown')",
    ] {
        let mut connection = legacy_prefix(FIRST_FEATURE_VERSION, 12)?;
        connection.execute_batch(damage)?;
        let before = history(&connection)?;
        assert!(
            reconcile_feature_history(&mut connection).is_err(),
            "case=current damage={damage}"
        );
        assert_eq!(history(&connection)?, before, "case=current damage={damage}");
    }
    Ok(())
}

#[test]
fn feature_history_sql_failure_rolls_back_the_whole_mapping() -> Result<()> {
    for start in [81, 83, 89, 91] {
        let mut connection = legacy_prefix(start, 12)?;
        connection.execute_batch(&format!(
            "CREATE TRIGGER reject_history BEFORE UPDATE ON schema_migrations
             WHEN OLD.version={start} BEGIN SELECT RAISE(ABORT,'injected history failure'); END;",
        ))?;
        let before = history(&connection)?;
        assert!(reconcile_feature_history(&mut connection).is_err());
        assert_eq!(history(&connection)?, before);
    }
    Ok(())
}

#[test]
fn feature_history_leaves_fresh_published_and_current_prefixes_unchanged() -> Result<()> {
    let mut connection = legacy_prefix(81, 0)?;
    reconcile_feature_history(&mut connection)?;
    assert!(history(&connection)?.is_empty());
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| (81..FIRST_FEATURE_VERSION).contains(&migration.version))
    {
        connection.execute(
            "INSERT INTO schema_migrations VALUES (?1,?2,'published-timestamp')",
            rusqlite::params![migration.version, migration.name],
        )?;
        let before = history(&connection)?;
        reconcile_feature_history(&mut connection)?;
        assert_eq!(
            history(&connection)?,
            before,
            "case=published version={}",
            migration.version
        );
    }
    for count in 0..=12 {
        let mut connection = legacy_prefix(FIRST_FEATURE_VERSION, count)?;
        let before = history(&connection)?;
        reconcile_feature_history(&mut connection)?;
        assert_eq!(history(&connection)?, before, "case=current count={count}");
    }
    Ok(())
}

#[test]
fn feature_history_remapped_prefixes_accept_published_catchup_without_changes() -> Result<()> {
    for start in [81, 83, 89, 91] {
        for count in 0..=12 {
            let mut connection = legacy_prefix(start, count)?;
            reconcile_feature_history(&mut connection)?;
            for migration in MIGRATIONS
                .iter()
                .filter(|migration| (81..FIRST_FEATURE_VERSION).contains(&migration.version))
            {
                connection.execute(
                    "INSERT OR IGNORE INTO schema_migrations VALUES (?1,?2,'published-timestamp')",
                    rusqlite::params![migration.version, migration.name],
                )?;
                let before = history(&connection)?;
                reconcile_feature_history(&mut connection)?;
                assert_eq!(history(&connection)?, before);
            }
        }
    }
    Ok(())
}

#[test]
fn published_and_feature_lineage_versions_and_names_remain_exact() {
    let expected = [
        (81, "messages_trusted_operator_anchor_index"),
        (82, "agent_template_remote_source_retry_deadline"),
        (83, "task_result_recovery_budget"),
        (84, "interrupted_replay_source_final_settlement"),
        (85, "briefs_agent_latest_index"),
        (86, "provider_admission_fences"),
        (87, "agent_message_wait_reply_outcomes"),
        (88, "provider_route_throttle_and_rate_limit_outcomes"),
        (89, "provider_candidate_payment_required"),
        (90, "provider_cooldown_safe_cause"),
        (91, "provider_recovery_deterministic_outcomes"),
        (92, "source_revision_repair_blocks"),
        (93, "episode_memory_results"),
        (94, "explicit_episode_continuity"),
        (95, "control_command_receipts_and_cancellation_obligations"),
        (96, "qualified_input_evidence"),
        (97, "original_input_mutation_receipts"),
        (98, "qualified_work_wait_continuation"),
        (99, "actual_dispatch_memory_responsibility"),
        (100, "qualified_task_result_domain"),
        (101, "qualified_scheduling_domain"),
        (102, "original_input_birth_frontier"),
        (103, "original_current_read_qualification"),
        (104, "original_turnless_command_creation"),
    ];
    let actual: Vec<_> = MIGRATIONS
        .iter()
        .filter(|migration| (81..=LAST_FEATURE_VERSION).contains(&migration.version))
        .map(|migration| (migration.version, migration.name))
        .collect();
    assert_eq!(actual.as_slice(), expected.as_slice());
}
