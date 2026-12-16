use super::*;
use crate::types::AgentVisibility;
use chrono::{TimeZone, Utc};
use tempfile::tempdir;

fn identity(
    agent_id: &str,
    kind: AgentKind,
    visibility: AgentVisibility,
    ownership: AgentOwnership,
    preset: AgentProfilePreset,
    parent_agent_id: Option<&str>,
    task_id: Option<&str>,
) -> AgentIdentityRecord {
    let created_at = Utc.with_ymd_and_hms(2026, 9, 6, 0, 0, 0).unwrap();
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        kind,
        visibility,
        ownership,
        preset,
        parent_agent_id.map(str::to_string),
        task_id.map(str::to_string),
    );
    identity.created_at = created_at;
    identity.updated_at = created_at;
    identity
}

fn supervision_task(task_id: &str, owner_agent_id: &str, child_agent_id: &str) -> TaskRecord {
    let created_at = Utc.with_ymd_and_hms(2026, 9, 6, 0, 0, 1).unwrap();
    TaskRecord {
        id: task_id.into(),
        agent_id: owner_agent_id.into(),
        kind: TaskKind::ChildAgentTask,
        status: crate::types::TaskStatus::Running,
        created_at,
        updated_at: created_at,
        parent_message_id: None,
        work_item_id: Some("work-parent".into()),
        summary: None,
        detail: Some(serde_json::json!({
            "child_agent_id": child_agent_id,
            "created_new_subagent": true,
        })),
        recovery: None,
    }
}

#[test]
fn backfill_dry_run_apply_and_retry_are_idempotent() -> Result<()> {
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("state/runtime.sqlite");
    let lock_path = temp_dir.path().join("state/runtime.lock");
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    let worker = identity(
        "worker",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    db.agent_identities().upsert(&worker)?;
    let original_identity_payload: String = db.connection()?.query_row(
        "SELECT payload_json FROM agent_identities WHERE agent_id = 'worker'",
        [],
        |row| row.get(0),
    )?;

    let dry_run = db.agent_canonical_relations().backfill(false, 5)?;
    assert_eq!(dry_run.run_id, None);
    assert_eq!(dry_run.scanned_agents, 1);
    assert_eq!(dry_run.changed_agents, 1);
    assert_eq!(dry_run.migrated_axes, 4);
    assert_eq!(
        db.agent_canonical_relations()
            .latest("worker")?
            .unwrap()
            .sources
            .durability,
        Some(AgentCanonicalValueSource::Legacy)
    );

    let applied = db.agent_canonical_relations().backfill(true, 5)?;
    assert!(applied.run_id.is_some());
    assert_eq!(applied.changed_agents, 1);
    assert_eq!(applied.diagnostic_agents, 0);
    let projection = db.agent_canonical_relations().latest("worker")?.unwrap();
    assert_eq!(
        projection.sources.durability,
        Some(AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection.sources.lifecycle_attachment,
        Some(AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection.sources.capability_policy,
        Some(AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection.sources.message_policy,
        Some(AgentCanonicalValueSource::Canonical)
    );

    let retry = db.agent_canonical_relations().backfill(true, 5)?;
    assert_eq!(retry.changed_agents, 0);
    assert_eq!(retry.unchanged_agents, 1);
    assert_eq!(retry.migrated_axes, 0);
    let identity_payload: String = db.connection()?.query_row(
        "SELECT payload_json FROM agent_identities WHERE agent_id = 'worker'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(identity_payload, original_identity_payload);
    let outcome_count: i64 = db.connection()?.query_row(
        "SELECT COUNT(*) FROM agent_relation_backfill_outcomes",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(outcome_count, 2);
    Ok(())
}

#[test]
fn backfill_resumes_running_run_from_per_agent_checkpoints_after_reopen() -> Result<()> {
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("state/runtime.sqlite");
    let lock_path = temp_dir.path().join("state/runtime.lock");
    let run_id = "agent-relations-interrupted";
    let started_at = Utc.with_ymd_and_hms(2026, 9, 6, 1, 0, 0).unwrap();
    {
        let db = crate::runtime_db::RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
        for agent_id in ["agent-a", "agent-b"] {
            db.agent_identities().upsert(&identity(
                agent_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            ))?;
        }
        db.transaction(|tx| {
            tx.execute(
                "INSERT INTO agent_relation_backfill_runs (
                   run_id, status, started_at, updated_at
                 ) VALUES (?1, 'running', ?2, ?2)",
                params![run_id, timestamp(started_at)],
            )?;
            RELATIONS.backfill_agent_relations_tx(tx, "agent-a", true, Some(run_id))?;
            Ok(())
        })?;
    }

    let reopened = crate::runtime_db::RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    let report = reopened.agent_canonical_relations().backfill(true, 5)?;
    assert_eq!(report.run_id.as_deref(), Some(run_id));
    assert_eq!(report.started_at, started_at);
    assert_eq!(report.scanned_agents, 2);
    assert_eq!(report.changed_agents, 2);
    let run_status: String = reopened.connection()?.query_row(
        "SELECT status FROM agent_relation_backfill_runs WHERE run_id = ?1",
        [run_id],
        |row| row.get(0),
    )?;
    assert_eq!(run_status, "completed");
    let outcome_count: i64 = reopened.connection()?.query_row(
        "SELECT COUNT(*) FROM agent_relation_backfill_outcomes WHERE run_id = ?1",
        [run_id],
        |row| row.get(0),
    )?;
    assert_eq!(outcome_count, 2);
    for agent_id in ["agent-a", "agent-b"] {
        let projection = reopened
            .agent_canonical_relations()
            .latest(agent_id)?
            .unwrap();
        assert_eq!(
            projection.sources.durability,
            Some(AgentCanonicalValueSource::Canonical)
        );
    }
    Ok(())
}

#[test]
fn backfill_report_does_not_migrate_and_apply_can_record_pre_migration_backup() -> Result<()> {
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("state/runtime.sqlite");
    let lock_path = temp_dir.path().join("state/runtime.lock");
    {
        let db = crate::runtime_db::RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
        db.agent_identities().upsert(&identity(
            "worker",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        ))?;
        let connection = db.connection()?;
        crate::runtime_db::migrations::rewind_post_v126_schema_for_test(&connection)?;
        crate::runtime_db::migrations::rewind_canonical_work_schema_for_test(&connection)?;
        connection.execute_batch(
            "DROP TABLE operator_inbox_causes;
             DROP TABLE operator_inbox_recent;
             DROP TABLE operator_inbox_work_owners;
             DROP TABLE source_revision_repair_block_publications;
             DROP TABLE source_revision_repair_block_sources;
             DROP TABLE source_revision_repair_blocks;
             DROP TABLE command_task_creation_sources;
             DROP TABLE IF EXISTS current_read_qualification;
             DROP TABLE IF EXISTS current_read_revisions;
             DROP TABLE IF EXISTS input_query_birth_members;
             DROP TABLE IF EXISTS input_query_birth_cursors;
             DROP INDEX input_native_known_current;
             DROP INDEX input_native_known_fixed;
             DROP INDEX input_native_known_recovery;
             DROP TABLE task_stop_effects;
             DROP TABLE task_status_child_observers;
             DROP TABLE IF EXISTS task_status_fixed_delegations;
             DROP TABLE IF EXISTS task_status_fixed_controls;
             DROP TABLE IF EXISTS task_status_source_inventory;
             DROP TABLE IF EXISTS task_status_delegation_sources;
             DROP TABLE IF EXISTS task_status_control_sources;
             DROP TABLE IF EXISTS task_query_task_members;
             DROP TABLE IF EXISTS task_query_task_births;
             DROP TABLE IF EXISTS task_query_birth_cursors;
             DROP TABLE IF EXISTS task_query_task_inventory;
             DROP TABLE IF EXISTS task_message_order_headers;
             DROP TABLE IF EXISTS task_message_sources;
             DROP TABLE IF EXISTS task_message_source_inventory;
             DROP TABLE IF EXISTS task_domain_seed_recovery_current;
             DROP TABLE IF EXISTS task_domain_import_inventory;
             DROP TABLE IF EXISTS task_domain_records;
             DROP TABLE task_domain_current;
             DROP TABLE IF EXISTS task_domain_eligibility;
             DROP TABLE IF EXISTS task_domain_captures;
             DROP TABLE dispatch_memory_retired_handoffs;
             DROP TABLE dispatch_memory_auto_commands;
             DROP TABLE dispatch_memory_checkpoints;
             DROP TABLE dispatch_memory_legacy_dispatches;
             DROP TABLE IF EXISTS work_domain_seed_recovery_current;
             DROP TABLE work_domain_wait_edges;
             DROP TABLE work_domain_result_heads;
             DROP TABLE IF EXISTS work_domain_records;
             DROP TABLE work_domain_current;
             DROP TABLE IF EXISTS work_domain_eligibility;
             DROP TABLE IF EXISTS work_domain_captures;
             DROP TABLE agent_message_wait_outcomes;
             ALTER TABLE provider_quota_incidents DROP COLUMN cause_json;
             ALTER TABLE provider_quota_incidents DROP COLUMN server_not_before;
             ALTER TABLE provider_quota_incidents DROP COLUMN probe_token;
             ALTER TABLE provider_quota_incidents DROP COLUMN probe_lease_until;
             ALTER TABLE provider_quota_incidents DROP COLUMN cooldown_policy;
             DROP TABLE provider_queue_parking;
             DROP TABLE provider_recovery_requests;
             DROP TABLE provider_recovery_episodes;
             DROP TABLE provider_transport_incidents;
             DROP TABLE provider_candidate_incidents;
             DROP TABLE provider_route_throttle_incidents;
             DROP TABLE task_result_recovery_admissions;
             DROP TABLE task_result_settlements;
             DROP TABLE agent_relation_backfill_outcomes;
             DROP TABLE agent_relation_backfill_runs;
             DROP TABLE agent_message_deliveries;
             DROP INDEX idx_agent_deletion_jobs_status_retry_created;
             ALTER TABLE agent_deletion_jobs DROP COLUMN next_attempt_at;
             DELETE FROM schema_migrations WHERE version > 59;",
        )?;
    }

    let inspection =
        crate::runtime_db::RuntimeDb::open_for_agent_relation_backfill(&db_path, &lock_path)?;
    assert_eq!(inspection.current_schema_version()?, 59);
    let report = inspection.agent_canonical_relations().backfill(false, 5)?;
    assert_eq!(report.scanned_agents, 1);
    assert_eq!(inspection.current_schema_version()?, 59);
    let backfill_table_count: i64 = inspection.connection()?.query_row(
        "SELECT COUNT(*) FROM sqlite_master
         WHERE type = 'table' AND name = 'agent_relation_backfill_runs'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(backfill_table_count, 0);

    let backup_path = inspection.create_agent_relation_backfill_backup()?;
    assert!(backup_path.is_file());
    let backup_version: i64 = rusqlite::Connection::open(&backup_path)?.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(backup_version, 59);
    drop(inspection);

    let migrated = crate::runtime_db::RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    let backup_path = backup_path.display().to_string();
    let applied = migrated.agent_canonical_relations().backfill_with_backup(
        true,
        5,
        Some(backup_path.clone()),
    )?;
    assert_eq!(
        migrated.current_schema_version()?,
        crate::runtime_db::max_known_migration_version()
    );
    assert_eq!(applied.backup_path.as_deref(), Some(backup_path.as_str()));
    Ok(())
}

#[test]
fn backfill_isolates_missing_supervision_evidence_and_migrates_clear_axes() -> Result<()> {
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("state/runtime.sqlite");
    let lock_path = temp_dir.path().join("state/runtime.lock");
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    let parent = identity(
        "parent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let child = identity(
        "child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent"),
        Some("missing-task"),
    );
    db.agent_identities().upsert(&parent)?;
    db.agent_identities().upsert(&child)?;

    let report = db.agent_canonical_relations().backfill(true, 10)?;
    assert_eq!(report.scanned_agents, 2);
    assert_eq!(report.diagnostic_agents, 1);
    let diagnostic = report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.agent_id == "child")
        .unwrap();
    assert!(diagnostic
        .migrated_axes
        .contains(&AgentCanonicalRelationAxis::Lineage));
    assert!(diagnostic
        .migrated_axes
        .contains(&AgentCanonicalRelationAxis::CapabilityPolicy));
    assert!(!diagnostic
        .migrated_axes
        .contains(&AgentCanonicalRelationAxis::MessagePolicy));
    assert!(diagnostic.issues.iter().any(|issue| {
        issue.axis == AgentCanonicalRelationAxis::Supervision
            && issue.resolution == AgentCanonicalResolution::MissingEvidence
    }));

    let projection = db.agent_canonical_relations().latest("child")?.unwrap();
    assert_eq!(
        projection.sources.lineage,
        Some(AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(projection.supervision, None);
    assert_eq!(
        projection.resolution,
        AgentCanonicalResolution::MissingEvidence
    );
    Ok(())
}

#[test]
fn backfill_uses_durable_task_evidence_for_supervised_children() -> Result<()> {
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("state/runtime.sqlite");
    let lock_path = temp_dir.path().join("state/runtime.lock");
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    let parent = identity(
        "parent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let child = identity(
        "child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent"),
        Some("task-child"),
    );
    db.agent_identities().upsert(&parent)?;
    db.agent_identities().upsert(&child)?;
    db.tasks()
        .upsert(&supervision_task("task-child", "parent", "child"))?;

    let report = db.agent_canonical_relations().backfill(true, 10)?;
    assert_eq!(report.diagnostic_agents, 0);
    let projection = db.agent_canonical_relations().latest("child")?.unwrap();
    assert_eq!(projection.resolution, AgentCanonicalResolution::Resolved);
    assert_eq!(
        projection.sources.supervision,
        Some(AgentCanonicalValueSource::Canonical)
    );
    assert_eq!(
        projection
            .supervision
            .as_ref()
            .and_then(|record| record.delegated_from_work_item_id.as_deref()),
        Some("work-parent")
    );
    Ok(())
}

#[test]
fn backfill_preserves_tombstoned_identity_and_task_while_closing_supervision() -> Result<()> {
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("state/runtime.sqlite");
    let lock_path = temp_dir.path().join("state/runtime.lock");
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    let parent = identity(
        "parent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let mut child = identity(
        "child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent"),
        Some("task-child"),
    );
    child.status = AgentRegistryStatus::Deleted;
    child.deleted_at = Some(child.updated_at);
    let task = supervision_task("task-child", "parent", "child");
    db.agent_identities().upsert(&parent)?;
    db.agent_identities().upsert(&child)?;
    db.tasks().upsert(&task)?;
    let identity_payload_before: String = db.connection()?.query_row(
        "SELECT payload_json FROM agent_identities WHERE agent_id = 'child'",
        [],
        |row| row.get(0),
    )?;
    let task_payload_before: String = db.connection()?.query_row(
        "SELECT payload_json FROM tasks WHERE task_id = 'task-child'",
        [],
        |row| row.get(0),
    )?;

    let report = db.agent_canonical_relations().backfill(true, 5)?;
    assert_eq!(report.diagnostic_agents, 0);
    let projection = db.agent_canonical_relations().latest("child")?.unwrap();
    assert_eq!(
        projection.identity_lifecycle,
        AgentIdentityLifecycle::Deleted
    );
    assert_eq!(
        projection.lifecycle_fence,
        AgentLifecycleFenceState::Tombstoned
    );
    assert_eq!(
        projection.supervision.as_ref().unwrap().state,
        AgentSupervisionState::Closed
    );
    let identity_payload_after: String = db.connection()?.query_row(
        "SELECT payload_json FROM agent_identities WHERE agent_id = 'child'",
        [],
        |row| row.get(0),
    )?;
    let task_payload_after: String = db.connection()?.query_row(
        "SELECT payload_json FROM tasks WHERE task_id = 'task-child'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(identity_payload_after, identity_payload_before);
    assert_eq!(task_payload_after, task_payload_before);
    Ok(())
}

#[test]
fn deletion_fence_and_finalize_transition_supervision_atomically() -> Result<()> {
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("state/runtime.sqlite");
    let lock_path = temp_dir.path().join("state/runtime.lock");
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
    let parent = identity(
        "parent",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let child = identity(
        "child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some("parent"),
        Some("task-child"),
    );
    db.agent_identities().upsert(&parent)?;
    db.agent_identities().create_with_relations(
        &child,
        &supervised_creation_records(&child, "parent", "task-child", Some("work-parent")),
    )?;

    let (deleting, job, created) =
        db.agent_deletions()
            .begin("child", child.revision, "operator", false)?;
    assert!(created);
    assert_eq!(deleting.status, AgentRegistryStatus::Deleting);
    let fenced = db.agent_canonical_relations().latest("child")?.unwrap();
    assert_eq!(
        fenced.supervision.as_ref().unwrap().state,
        AgentSupervisionState::CleanupRequired
    );
    assert_eq!(
        fenced.supervision.as_ref().unwrap().revision,
        deleting.revision
    );

    crate::runtime_db::agent_deletion_cleanup::settle_execution(
        &db,
        &child.agent_id,
        child.incarnation,
        Utc::now(),
    )?;
    crate::runtime_db::agent_deletion_cleanup::handoff::transfer_fixture(&db, &job)?;
    crate::runtime_db::agent_deletion_cleanup::purge_private_history(
        &db,
        &child.agent_id,
        child.incarnation,
        Utc::now(),
    )?;
    let (deleted, completed_job) = db.agent_deletions().finalize(&job)?;
    assert_eq!(deleted.status, AgentRegistryStatus::Deleted);
    assert_eq!(
        completed_job.status,
        crate::types::AgentDeletionStatus::Completed
    );
    let tombstoned = db.agent_canonical_relations().latest("child")?.unwrap();
    assert_eq!(
        tombstoned.supervision.as_ref().unwrap().state,
        AgentSupervisionState::Closed
    );
    assert_eq!(
        tombstoned.supervision.as_ref().unwrap().revision,
        deleted.revision
    );
    Ok(())
}
