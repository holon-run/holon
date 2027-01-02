//! A sealed ID owns one private store, not one store per incarnation.
//! Never infer a projection's generation from its timestamp or observer.
use super::super::agent_deletion_cleanup::{
    assert_sealed_passive_agent_state_tx, check_sealed_projections_tx,
    collect_non_sealed_private_table_blockers_tx, purge_sealed_projections_tx,
    SEALED_PASSIVE_STATE_AND_POLICY_TABLES, SEALED_PROJECTIONS,
};
use super::*;
use crate::types::{AgentDeletionMode, AgentDeletionRequiredInput};
use holon_domain::SealedIdCleanup;
use rusqlite::types::ValueRef;

pub(super) const AUDIT_ERASURE_NOTICE: &str =
    "Target-scoped deletion_quiesce and agent_recreated audit_events rows for this sealed agent_id across all incarnations will be permanently deleted without payload archival and cannot be recovered after commit; only the host-scoped cleanup summary will be retained.";

pub(super) const STATE_AND_POLICY_ERASURE_NOTICE: &str =
    "Passive stopped agent_states, agent_bootstraps, capability/message policy rules and records, durability records, and lifecycle attachment records (including historical revisions) for this sealed agent_id will be permanently deleted without payload archival and cannot be recovered after commit; only the host-scoped cleanup summary will be retained.";

pub(super) struct Assessment {
    pub counts: SealedIdCleanup,
    pub digest: String,
    pub blockers: Vec<String>,
    /// The job still carries historical `completed_at` / `required_input`
    /// residue from a pre-#6013 terminalizer. Only accepted together with
    /// every other seal invariant; recorded in the diagnostic so the
    /// operator sees the legacy metadata before applying.
    pub legacy_metadata: Vec<String>,
}

// Historical `completed_at` / `required_input` residue is only metadata on a
// job that is already stopped in `needs_attention / finalize`. The typed job
// row is already part of the projection snapshot above, so any drift in that
// metadata between inspect and apply invalidates the confirmation token. This
// helper only reports which legacy fields are present, from the stored row.
fn legacy_job_metadata(job: &AgentDeletionJob) -> Vec<String> {
    let mut legacy = Vec::new();
    if job.completed_at.is_some() {
        legacy.push("completed_at".to_owned());
    }
    if job.required_input.is_some() {
        legacy.push("required_input".to_owned());
    }
    legacy
}

pub(super) fn token(hash: &str) -> String {
    format!(
        "deleted_cleanup_repair:{}",
        sha256_hex(&format!("finish_deleted_cleanup:v1:{hash}"))
    )
}

// Hash the complete typed rows (including unknown/new columns), not just keys or
// counts. Queries have a total order. No private values leave the transaction.
fn snapshot(tx: &Transaction<'_>, id: &str, hash: &mut Sha256, sql: &str) -> Result<u64> {
    hash.update((sql.len() as u64).to_be_bytes());
    hash.update(sql);
    let mut statement = tx.prepare(sql)?;
    let width = statement.column_count();
    let mut rows = statement.query([id])?;
    let mut count = 0u64;
    while let Some(row) = rows.next()? {
        hash.update((width as u64).to_be_bytes());
        for i in 0..width {
            let value = row.get_ref(i)?;
            hash.update([value.data_type() as u8]);
            match value {
                ValueRef::Null => {}
                ValueRef::Integer(n) => hash.update(n.to_be_bytes()),
                ValueRef::Real(n) => hash.update(n.to_be_bytes()),
                ValueRef::Text(s) | ValueRef::Blob(s) => {
                    hash.update((s.len() as u64).to_be_bytes());
                    hash.update(s);
                }
            }
        }
        count += 1;
    }
    hash.update(count.to_be_bytes());
    Ok(count)
}

fn references_target_table(references_tail: &str, target: &str) -> bool {
    let bytes = references_tail.as_bytes();
    let needle = target.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return false;
    }
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut pos = 0;
    while let Some(offset) = references_tail[pos..].find(target) {
        let start = pos + offset;
        let end = start + needle.len();
        let before_ok = start == 0 || !is_ident(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_ident(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

// The reader pool forbids PRAGMAs. Reject unexpected references from the
// catalog during inspection; check SQLite's resolved FK graph on the writer.
fn known_schema(tx: &Transaction<'_>) -> Result<bool> {
    let has_cap_rules = table_exists_tx(tx, "agent_capability_policy_rules")?;
    let has_msg_rules = table_exists_tx(tx, "agent_message_policy_rules")?;
    let mut statement = tx.prepare(
        "SELECT type, tbl_name, lower(sql) FROM sqlite_schema
         WHERE type='trigger' OR (type='table' AND instr(lower(sql),'references')>0)",
    )?;
    let mut rows = statement.query([])?;
    let mut found_inbox_causes = false;
    let mut found_cap_rules = !has_cap_rules;
    let mut found_msg_rules = !has_msg_rules;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let table: String = row.get(1)?;
        let ddl: String = row.get(2)?;
        if kind == "table" && table == "operator_inbox_causes" {
            let normalized = ddl.split_whitespace().collect::<String>();
            found_inbox_causes = normalized.matches("references").count() == 1
                && normalized.ends_with(
                    "foreignkey(principal_id,brief_id)referencesoperator_inbox_recent(principal_id,brief_id)ondeletecascade)",
                );
        } else if kind == "table" && table == "agent_capability_policy_rules" {
            let normalized = ddl.split_whitespace().collect::<String>();
            found_cap_rules = normalized.matches("references").count() == 1
                && normalized.ends_with(
                    "foreignkey(agent_id,revision)referencesagent_capability_policy_records(agent_id,revision)ondeletecascade)",
                );
        } else if kind == "table" && table == "agent_message_policy_rules" {
            let normalized = ddl.split_whitespace().collect::<String>();
            found_msg_rules = normalized.matches("references").count() == 1
                && normalized.ends_with(
                    "foreignkey(agent_id,revision)referencesagent_message_policy_records(agent_id,revision)ondeletecascade)",
                );
        } else if (kind == "trigger"
            && (table.eq_ignore_ascii_case("audit_events")
                || SEALED_PASSIVE_STATE_AND_POLICY_TABLES
                    .iter()
                    .any(|t| table.eq_ignore_ascii_case(t)))
            && ddl.contains("delete"))
            || (kind == "table"
                && ddl.split_once("references").is_some_and(|(_, references)| {
                    references_target_table(references, "audit_events")
                        || SEALED_PASSIVE_STATE_AND_POLICY_TABLES
                            .iter()
                            .any(|target| references_target_table(references, target))
                }))
            || SEALED_PROJECTIONS
                .into_iter()
                .chain(["operator_inbox_causes"])
                .any(|target| {
                    if kind == "trigger" {
                        table.eq_ignore_ascii_case(target)
                    } else {
                        // The inbox itself references briefs. Only inbound
                        // edges can cascade when deleting an inbox row.
                        ddl.split_once("references").is_some_and(|(_, references)| {
                            references_target_table(references, target)
                        })
                    }
                })
        {
            return Ok(false);
        }
    }
    Ok(found_inbox_causes && found_cap_rules && found_msg_rules)
}

fn known_cascades(tx: &Transaction<'_>) -> Result<bool> {
    let mut expected: Vec<(&str, &str, usize, &str)> = Vec::new();
    if table_exists_tx(tx, "agent_capability_policy_rules")? {
        expected.push((
            "agent_capability_policy_rules",
            "agent_capability_policy_records",
            0,
            "agent_id",
        ));
        expected.push((
            "agent_capability_policy_rules",
            "agent_capability_policy_records",
            1,
            "revision",
        ));
    }
    if table_exists_tx(tx, "agent_message_policy_rules")? {
        expected.push((
            "agent_message_policy_rules",
            "agent_message_policy_records",
            0,
            "agent_id",
        ));
        expected.push((
            "agent_message_policy_rules",
            "agent_message_policy_records",
            1,
            "revision",
        ));
    }
    expected.push((
        "operator_inbox_causes",
        "operator_inbox_recent",
        0,
        "principal_id",
    ));
    expected.push((
        "operator_inbox_causes",
        "operator_inbox_recent",
        1,
        "brief_id",
    ));

    let mut statement = tx.prepare(
        "SELECT s.name, f.\"table\", f.seq, f.\"from\", f.\"to\", f.on_delete
         FROM sqlite_schema s JOIN pragma_foreign_key_list(s.name) f
         WHERE s.type='table' AND lower(f.\"table\") IN
         ('agent_brief_read_cursors','memory_index_cursors','operator_notifications',
          'operator_inbox_recent','operator_inbox_causes','audit_events',
          'agent_states','agent_bootstraps','agent_capability_policy_rules',
          'agent_capability_policy_records','agent_message_policy_rules',
          'agent_message_policy_records','agent_durability_records',
          'agent_lifecycle_attachment_records')
         ORDER BY s.name, f.seq",
    )?;
    let mut rows = statement.query([])?;
    for &(child_table, parent_table, seq, key) in &expected {
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        if row.get::<_, String>(0)? != child_table
            || row.get::<_, String>(1)? != parent_table
            || row.get::<_, usize>(2)? != seq
            || row.get::<_, String>(3)? != key
            || row.get::<_, Option<String>>(4)?.as_deref() != Some(key)
            || row.get::<_, String>(5)? != "CASCADE"
        {
            return Ok(false);
        }
    }
    Ok(rows.next()?.is_none()
        && tx.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, bool>(0))?)
}

pub(super) fn inspect(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    job: &AgentDeletionJob,
) -> Result<Option<Assessment>> {
    if !matches!(
        job.status,
        AgentDeletionStatus::NeedsAttention | AgentDeletionStatus::Quarantined
    ) || job.phase != AgentDeletionPhase::Finalize
    {
        return Ok(None);
    }
    let id = &identity.agent_id;
    let mut a = Assessment {
        counts: Default::default(),
        digest: String::new(),
        blockers: Vec::new(),
        legacy_metadata: Vec::new(),
    };
    let mut hash = Sha256::new();
    let mut counts = [0; 4];
    for (count, table) in counts.iter_mut().zip(SEALED_PROJECTIONS) {
        if table_exists_tx(tx, table)? {
            *count = snapshot(
                tx,
                id,
                &mut hash,
                &format!("SELECT * FROM {table} WHERE agent_id = ?1 ORDER BY rowid"),
            )?;
        }
    }
    let [read_cursors, index_cursors, notifications, inbox_records] = counts;
    let inbox_causes = snapshot(
        tx,
        id,
        &mut hash,
        "SELECT c.* FROM operator_inbox_causes c JOIN operator_inbox_recent r USING(principal_id,brief_id) WHERE r.agent_id=?1 ORDER BY c.rowid",
    )?;
    let (deletion_quiesce_audits, agent_recreated_audits) = if table_exists_tx(tx, "audit_events")?
    {
        let quiesce = snapshot(
            tx,
            id,
            &mut hash,
            "SELECT rowid, * FROM audit_events WHERE agent_id = ?1 AND kind = 'deletion_quiesce' ORDER BY rowid",
        )?;
        let recreated = snapshot(
            tx,
            id,
            &mut hash,
            "SELECT rowid, * FROM audit_events WHERE agent_id = ?1 AND kind = 'agent_recreated' ORDER BY rowid",
        )?;
        (quiesce, recreated)
    } else {
        (0, 0)
    };
    let mut state_and_policy_counts = [0u64; 8];
    for (count, table) in state_and_policy_counts
        .iter_mut()
        .zip(SEALED_PASSIVE_STATE_AND_POLICY_TABLES)
    {
        if table_exists_tx(tx, table)? {
            *count = snapshot(
                tx,
                id,
                &mut hash,
                &format!("SELECT rowid, * FROM {table} WHERE agent_id = ?1 ORDER BY rowid"),
            )?;
        }
    }
    let [agent_states, agent_bootstraps, agent_capability_policy_rules, agent_capability_policy_records, agent_message_policy_rules, agent_message_policy_records, agent_durability_records, agent_lifecycle_attachment_records] =
        state_and_policy_counts;
    let irreversible_audit_erasure = deletion_quiesce_audits > 0 || agent_recreated_audits > 0;
    let irreversible_state_and_policy_erasure =
        state_and_policy_counts.iter().any(|&count| count > 0);
    a.counts = SealedIdCleanup {
        read_cursors,
        index_cursors,
        notifications,
        inbox_records,
        inbox_causes,
        deletion_quiesce_audits,
        agent_recreated_audits,
        irreversible_audit_erasure,
        audit_erasure_notice: irreversible_audit_erasure.then(|| AUDIT_ERASURE_NOTICE.to_owned()),
        agent_states,
        agent_bootstraps,
        agent_capability_policy_rules,
        agent_capability_policy_records,
        agent_message_policy_rules,
        agent_message_policy_records,
        agent_durability_records,
        agent_lifecycle_attachment_records,
        irreversible_state_and_policy_erasure,
        state_and_policy_erasure_notice: irreversible_state_and_policy_erasure
            .then(|| STATE_AND_POLICY_ERASURE_NOTICE.to_owned()),
    };
    a.legacy_metadata = legacy_job_metadata(job);

    // Evaluate all indexed structural, passive-state, and non-sealed private-table
    // blockers BEFORE scanning unindexed JSON expressions (`provider_recovery_*`
    // and `dispatch_memory_auto_commands`), so blocked conversational tombstones
    // on 100+ GB databases fail closed in <1 ms while listing every hit table.
    // Reincarnation is strictly revision-increasing. A `cleanup_repair` job
    // pins the exact tombstone revision; a legacy `delete` / `parent_cleanup`
    // job that already tombstoned the identity recorded the pre-fence revision
    // (`expected_identity_revision <= identity.revision`).
    let aligned: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_identities i JOIN agent_deletion_jobs j USING(agent_id)
         JOIN agent_identity_reservations r USING(agent_id)
         WHERE i.agent_id=?1 AND i.status='deleted' AND j.deletion_id=?2
           AND r.reservation_state='retired' AND r.retired_at IS NOT NULL
           AND j.status IN ('needs_attention','quarantined') AND j.phase='finalize')",
        params![id, job.deletion_id],
        |r| r.get(0),
    )?;
    let revision_ok = if job.mode == AgentDeletionMode::CleanupRepair {
        job.expected_identity_revision == identity.revision
    } else {
        job.expected_identity_revision <= identity.revision
    };
    let timestamp_ok = identity.incarnation == 1
        || job.mode == AgentDeletionMode::CleanupRepair
        || job.created_at >= identity.created_at;
    if !aligned
        || job.agent_id != *id
        || job.deletion_id.is_empty()
        || identity.incarnation == 0
        || identity.deleted_at.is_none()
        || !timestamp_ok
        || !revision_ok
        || job.required_input == Some(AgentDeletionRequiredInput::AbandonDecision)
        || job.workspace_conflict.is_some()
    {
        a.blockers.push("deleted_cleanup_job_mismatch".into());
    }
    if scalar_tx(
        tx,
        "SELECT EXISTS(SELECT 1 FROM agent_supervisions WHERE (supervisor_agent_id=?1 OR child_agent_id=?1) AND state!='closed') OR EXISTS(SELECT 1 FROM pending_artifact_deletions WHERE agent_id=?1)",
        id,
    )? != 0
    {
        a.blockers.push("deleted_cleanup_unsettled".into());
    }
    if scalar_tx(
        tx,
        "SELECT EXISTS(SELECT 1 FROM operator_notifications WHERE agent_id=?1 AND CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.agent_id') IS NOT agent_id OR json_extract(payload_json,'$.notification_id') IS NOT notification_id ELSE 1 END)
        OR EXISTS(SELECT 1 FROM operator_inbox_recent r JOIN briefs b ON b.evidence_id=r.brief_id WHERE r.agent_id=?1 AND b.agent_id!=?1)",
        id,
    )? != 0
    {
        a.blockers.push("deleted_cleanup_ownership_conflict".into());
    }
    if !known_schema(tx)? {
        a.blockers.push("deleted_cleanup_unknown_cascade".into());
    }
    if let Err(err) = assert_execution_settled_tx(tx, id) {
        if is_storage_or_io_error(&err) {
            return Err(err);
        }
        let blocker = classify_private_history_blocker(&err);
        if !a.blockers.contains(&blocker) {
            a.blockers.push(blocker);
        }
    }
    if let Err(err) = assert_no_live_resources_tx(tx, id) {
        if is_storage_or_io_error(&err) {
            return Err(err);
        }
        let blocker = classify_private_history_blocker(&err);
        if !a.blockers.contains(&blocker) {
            a.blockers.push(blocker);
        }
    }
    if let Err(err) = assert_sealed_passive_agent_state_tx(tx, id) {
        if is_storage_or_io_error(&err) {
            return Err(err);
        }
        a.blockers
            .push("deleted_cleanup_unsettled_agent_state".into());
        a.blockers
            .push("private_history_residue:agent_states".into());
    }
    for blocker in collect_non_sealed_private_table_blockers_tx(tx, id)? {
        if !a.blockers.contains(&blocker) {
            a.blockers.push(blocker);
        }
    }
    if !a.blockers.is_empty() {
        a.digest = format!("{:x}", hash.finalize());
        return Ok(Some(a));
    }

    if let Err(e) = check_sealed_projections_tx(tx, id, identity.incarnation) {
        if is_storage_or_io_error(&e) {
            return Err(e);
        }
        let blocker = classify_private_history_blocker(&e);
        if !a.blockers.contains(&blocker) {
            a.blockers.push(blocker);
        }
        a.digest = format!("{:x}", hash.finalize());
        return Ok(Some(a));
    }

    for (table, sql) in [
        (
            "provider_queue_parking",
            "SELECT * FROM provider_queue_parking WHERE agent_id=?1 ORDER BY rowid",
        ),
        (
            "provider_recovery_episodes",
            "SELECT * FROM provider_recovery_episodes WHERE CASE WHEN json_valid(binding_json) THEN json_extract(binding_json,'$.agent_id')=?1 ELSE 0 END ORDER BY episode_key",
        ),
        (
            "provider_recovery_requests",
            "SELECT * FROM provider_recovery_requests WHERE episode_key IN (SELECT episode_key FROM provider_recovery_episodes WHERE CASE WHEN json_valid(binding_json) THEN json_extract(binding_json,'$.agent_id')=?1 ELSE 0 END) OR (NOT EXISTS (SELECT 1 FROM provider_recovery_episodes e WHERE e.episode_key=provider_recovery_requests.episode_key) AND CASE WHEN json_valid(scopes_json) THEN EXISTS (SELECT 1 FROM json_each(scopes_json) s WHERE json_extract(s.value,'$.scope.agent_id')=?1 OR json_extract(s.value,'$.agent_id')=?1) ELSE 0 END) ORDER BY request_id",
        ),
        (
            "source_revision_repair_block_sources",
            "SELECT * FROM source_revision_repair_block_sources WHERE agent_id=?1 OR episode_id IN (SELECT episode_id FROM source_revision_repair_blocks WHERE agent_id=?1) ORDER BY agent_id, incarnation, message_id, episode_id",
        ),
        (
            "provider_recovery_budget_baselines",
            "SELECT * FROM provider_recovery_budget_baselines WHERE agent_id=?1 ORDER BY agent_id, root_message_id",
        ),
        (
            "provider_recovery_successors",
            "SELECT * FROM provider_recovery_successors WHERE agent_id=?1 ORDER BY agent_id, root_message_id, source_turn_id",
        ),
        (
            "queue_dispatch_order",
            "SELECT * FROM queue_dispatch_order WHERE agent_id=?1 ORDER BY agent_id, message_id",
        ),
        (
            "queue_injection_requests",
            "SELECT * FROM queue_injection_requests WHERE agent_id=?1 ORDER BY agent_id, message_id",
        ),
        (
            "queue_message_dispositions",
            "SELECT * FROM queue_message_dispositions WHERE agent_id=?1 ORDER BY agent_id, identity_incarnation, message_id",
        ),
    ] {
        if table_exists_tx(tx, table)? {
            snapshot(tx, id, &mut hash, sql)?;
        }
    }
    for sql in [
        "SELECT * FROM agent_identities WHERE agent_id=?1",
        "SELECT * FROM agent_deletion_jobs WHERE agent_id=?1",
        "SELECT * FROM agent_identity_reservations WHERE agent_id=?1",
        "SELECT * FROM deletion_handoffs WHERE agent_id=?1 ORDER BY rowid",
        "SELECT * FROM agent_supervisions WHERE supervisor_agent_id=?1 OR child_agent_id=?1 ORDER BY rowid",
    ] {
        snapshot(tx, id, &mut hash, sql)?;
    }
    a.digest = format!("{:x}", hash.finalize());
    Ok(Some(a))
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    id: &str,
    operator: &str,
    mut diagnostic: AgentHistoryLimboDiagnostic,
    facts: &RepairFacts,
) -> Result<AgentDeletionRepairResponse> {
    let job = facts.job.as_ref().context("missing sealed cleanup job")?;
    let sealed = facts
        .deleted_finish
        .as_ref()
        .context("missing sealed cleanup assessment")?;
    let now = Utc::now();
    ensure!(known_cascades(tx)?, "unknown sealed cleanup cascade");
    purge_sealed_projections_tx(tx, id, facts.identity.incarnation, &sealed.counts, now)?;
    let (identity, completed) = super::super::repositories::finalize_deletion_job_tx(tx, job)?;
    ensure!(
        identity.status == AgentRegistryStatus::Deleted
            && completed.status == AgentDeletionStatus::Completed
            && completed.deletion_id == job.deletion_id,
        "sealed cleanup finalization failed"
    );
    diagnostic.safe_to_repair = false;
    diagnostic.next_action = AgentDeletionRepairNextAction::InspectOnly;
    diagnostic.confirmation_token = None;
    let mut audit = audit_record(id, operator, &diagnostic, "applied", None, now);
    audit.scope = format!("finish_deleted_cleanup:{}", job.deletion_id);
    let response = AgentDeletionRepairResponse {
        applied: true,
        dry_run: false,
        idempotent: false,
        agent_id: id.to_owned(),
        before: diagnostic.before.clone(),
        after: diagnostic.after.clone(),
        diagnostic,
        audit_id: Some(audit.audit_id.clone()),
    };
    audit.repair_response = Some(Box::new(response.clone()));
    write_audit_tx(tx, &audit)?;
    assert_private_history_cleared_tx(tx, id)?;
    Ok(response)
}
