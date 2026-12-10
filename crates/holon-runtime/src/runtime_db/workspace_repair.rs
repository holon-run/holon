use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use holon_client::wire::{WorkspaceRepairResponse, WorkspaceRepairStatus as Status};
use rusqlite::Transaction;

use crate::{
    host::RuntimeHost,
    ids::deterministic_workspace_id,
    system::workspace::normalize_path,
    types::{
        agent_home_workspace_id, AgentState, BriefRecord, ContextEpisodeRecord, ExecutionRootEntry,
        WorkItemRecord, WorkItemRefKind, WorkspaceEntry, WorkspaceOccupancyRecord,
        AGENT_HOME_WORKSPACE_ID,
    },
};

use super::{
    persistence_certainty, workspace_context::WorkspaceContextChange, PersistenceCertainty,
    RuntimeDb,
};

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests;

impl RuntimeHost {
    /// Explicit operator repair; this does not change any agent's workspace selection.
    pub fn repair_workspace(&self, path: &Path) -> Result<WorkspaceRepairResponse> {
        let config = self.config();
        repair_workspace(
            self.runtime_db(),
            &config.data_dir,
            &config.default_agent_id,
            path,
        )
    }
}

pub(crate) fn repair_workspace(
    db: &RuntimeDb,
    data_dir: &Path,
    default_agent_id: &str,
    path: &Path,
) -> Result<WorkspaceRepairResponse> {
    ensure!(
        path.is_absolute(),
        "workspace repair requires an absolute path"
    );
    let anchor = normalize_path(path)?;
    let expected = deterministic_workspace_id(&anchor);
    let agents_root = normalize_path(&data_dir.join("agents"))?;
    let mut attempted_old_id = None;
    let result = db.write_workspace_context(|tx, ready| {
        let mut report = report(&expected);
        let result = inspect_and_repair(tx, &anchor, &agents_root, default_agent_id, &mut report);
        attempted_old_id.clone_from(&report.old_workspace_id);
        let change = result?;
        Ok((report, change.filter(|_| ready)))
    });
    let report = match result {
        Ok(report) => report,
        Err(error)
            if persistence_certainty(&error)
                == Some(PersistenceCertainty::DefinitelyNotCommitted) =>
        {
            let mut report = report(&expected);
            report.old_workspace_id = attempted_old_id;
            block(&mut report, "transaction_failed");
            report
        }
        Err(error) => {
            tracing::warn!(expected_workspace_id = %expected, "workspace repair outcome unconfirmed");
            return Err(error.context(
                "workspace repair outcome unconfirmed; give the diagnostic to the operator",
            ));
        }
    };
    match report.status {
        Status::Repaired => tracing::info!(
            status = "repaired", changed_rows = report.changed_rows,
            old_workspace_id = ?report.old_workspace_id,
            expected_workspace_id = %report.expected_workspace_id,
            "workspace repair"
        ),
        Status::Unchanged => tracing::debug!(
            status = "unchanged", changed_rows = report.changed_rows,
            reason = ?report.reason, expected_workspace_id = %report.expected_workspace_id,
            "workspace repair"
        ),
        Status::Blocked => tracing::warn!(
            status = "blocked", changed_rows = report.changed_rows,
            reason = ?report.reason, old_workspace_id = ?report.old_workspace_id,
            expected_workspace_id = %report.expected_workspace_id,
            "workspace repair"
        ),
    }
    Ok(report)
}

fn report(expected: &str) -> WorkspaceRepairResponse {
    WorkspaceRepairResponse {
        status: Status::Unchanged,
        changed_rows: 0,
        reason: None,
        old_workspace_id: None,
        expected_workspace_id: expected.to_owned(),
        operator_hint: None,
    }
}

fn block(report: &mut WorkspaceRepairResponse, reason: &str) {
    report.status = Status::Blocked;
    report.reason = Some(reason.to_owned());
    report.operator_hint = Some("Give this diagnostic to the operator for review.".into());
}

fn inspect_and_repair(
    tx: &Transaction<'_>,
    anchor: &Path,
    agents_root: &Path,
    default_agent_id: &str,
    report: &mut WorkspaceRepairResponse,
) -> Result<Option<WorkspaceContextChange>> {
    let (mut entry, mut payload) = match workspace_at(tx, anchor, report) {
        Ok(Some(candidate)) => candidate,
        Ok(None) => return Ok(None),
        Err(_) => {
            block(report, "unverifiable_workspace_entry");
            return Ok(None);
        }
    };
    let home_id = match agent_home_at(tx, anchor, agents_root, default_agent_id) {
        Ok(home_id) => home_id,
        Err(_) => {
            block(report, "unverifiable_agent_home");
            return Ok(None);
        }
    };
    if let Some(home_id) = &home_id {
        report.expected_workspace_id.clone_from(home_id);
    }
    if home_id.is_some()
        || entry.workspace_id == AGENT_HOME_WORKSPACE_ID
        || entry.workspace_id.starts_with("agent_home:")
        || entry.workspace_alias.as_deref() == Some(AGENT_HOME_WORKSPACE_ID)
        || entry.workspace_kind.as_deref() == Some("agent_home")
        || entry.owner_agent_id.is_some()
        || !matches!(entry.workspace_kind.as_deref(), None | Some("project"))
    {
        block(report, "protected_workspace");
        return Ok(None);
    }
    if entry.workspace_id == report.expected_workspace_id {
        report.reason = Some("current_id".into());
        return Ok(None);
    }
    if entry.created_at != entry.updated_at {
        block(report, "workspace_was_updated");
        return Ok(None);
    }
    let occupied = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspace_entries WHERE workspace_id = ?1)",
        [&report.expected_workspace_id],
        |row| row.get::<_, bool>(0),
    );
    match occupied {
        Ok(false) => {}
        Ok(true) => {
            block(report, "expected_id_occupied");
            return Ok(None);
        }
        Err(_) => {
            block(report, "unverifiable_workspace_entry");
            return Ok(None);
        }
    }
    if let Some(reason) = workspace_reference(tx, &entry.workspace_id) {
        block(report, reason);
        return Ok(None);
    }

    // Rewrite only the ID. Keep even metadata fields the current decoder does not know.
    payload["workspace_id"] = serde_json::Value::String(report.expected_workspace_id.clone());
    let changed = tx.execute(
        "UPDATE workspace_entries SET workspace_id = ?1, payload_json = ?2 WHERE workspace_id = ?3",
        rusqlite::params![
            report.expected_workspace_id,
            serde_json::to_string(&payload)?,
            entry.workspace_id
        ],
    )?;
    ensure!(
        changed == 1,
        "workspace repair did not update exactly one row"
    );
    report.status = Status::Repaired;
    report.changed_rows = 1;
    let old_workspace_id = std::mem::replace(
        &mut entry.workspace_id,
        report.expected_workspace_id.clone(),
    );
    Ok(Some(WorkspaceContextChange::RekeyEntry {
        old_workspace_id,
        entry,
    }))
}

fn workspace_at(
    tx: &Transaction<'_>,
    anchor: &Path,
    report: &mut WorkspaceRepairResponse,
) -> Result<Option<(WorkspaceEntry, serde_json::Value)>> {
    let mut statement = tx.prepare(
        "SELECT workspace_id, workspace_anchor, payload_json, workspace_alias,
                workspace_kind, owner_agent_id, repo_name, created_at, updated_at
         FROM workspace_entries",
    )?;
    let mut rows = statement.query([])?;
    let mut candidate = None;
    while let Some(row) = rows.next()? {
        let column_anchor: String = row.get(1)?;
        let column_matches = normalize_path(Path::new(&column_anchor))? == anchor;
        if column_matches && candidate.is_none() {
            report.old_workspace_id = Some(row.get(0)?);
        }
        let json: String = row.get(2)?;
        let entry: WorkspaceEntry = serde_json::from_str(&json)?;
        if !column_matches && normalize_path(&entry.workspace_anchor)? != anchor {
            continue;
        }
        if candidate.is_some() {
            report.old_workspace_id = None;
            block(report, "ambiguous_workspace_path");
            return Ok(None);
        }
        let time = |value: chrono::DateTime<chrono::Utc>| {
            value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };
        ensure!(
            entry.workspace_id == row.get::<_, String>(0)?
                && !entry.workspace_id.is_empty()
                && entry.workspace_anchor == anchor
                && column_anchor == anchor.to_str().context("workspace path is not UTF-8")?
                && entry.workspace_alias == row.get::<_, Option<String>>(3)?
                && entry.workspace_kind == row.get::<_, Option<String>>(4)?
                && entry.owner_agent_id == row.get::<_, Option<String>>(5)?
                && entry.repo_name == row.get::<_, Option<String>>(6)?
                && time(entry.created_at) == row.get::<_, String>(7)?
                && time(entry.updated_at) == row.get::<_, String>(8)?,
            "workspace columns and payload do not identify the normalized registration"
        );
        candidate = Some((entry, serde_json::from_str(&json)?));
    }
    if candidate.is_none() {
        report.reason = Some("not_registered".into());
    }
    Ok(candidate)
}

fn agent_home_at(
    tx: &Transaction<'_>,
    anchor: &Path,
    agents_root: &Path,
    default_agent_id: &str,
) -> Result<Option<String>> {
    let Some(agent_id) = anchor.strip_prefix(agents_root).ok().and_then(|path| {
        if path.components().count() == 1 {
            path.file_name().and_then(|name| name.to_str())
        } else {
            None
        }
    }) else {
        return Ok(None);
    };
    let known = agent_id == default_agent_id
        || tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_identities WHERE agent_id = ?1)",
            [agent_id],
            |row| row.get::<_, bool>(0),
        )?;
    Ok(known.then(|| agent_home_workspace_id(agent_id)))
}

fn workspace_reference(tx: &Transaction<'_>, id: &str) -> Option<&'static str> {
    fn scan<T: serde::de::DeserializeOwned>(
        tx: &Transaction<'_>,
        query: &str,
        id: &str,
        inspect: impl Fn(&T) -> (Option<&str>, bool),
    ) -> Result<bool> {
        let mut statement = tx.prepare(query)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let column: Option<String> = row.get(0)?;
            let payload: T = serde_json::from_str(&row.get::<_, String>(1)?)?;
            let (workspace, other_reference) = inspect(&payload);
            if column.as_deref() == Some(id) || workspace == Some(id) || other_reference {
                return Ok(true);
            }
            ensure!(
                workspace == column.as_deref(),
                "workspace column and payload disagree"
            );
        }
        Ok(false)
    }

    fn scan_payload<T: serde::de::DeserializeOwned>(
        tx: &Transaction<'_>,
        query: &str,
        references: impl Fn(&T) -> bool,
    ) -> Result<bool> {
        let mut statement = tx.prepare(query)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if references(&serde_json::from_str(&row.get::<_, String>(0)?)?) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    let checks = [
        (
            "agent_workspace_reference",
            scan::<AgentState>(
                tx,
                "SELECT active_workspace_id, payload_json FROM agent_states",
                id,
                |state| {
                    (
                        state
                            .active_workspace_entry
                            .as_ref()
                            .map(|active| active.workspace_id.as_str()),
                        state
                            .attached_workspaces
                            .iter()
                            .any(|attached| attached == id),
                    )
                },
            ),
        ),
        (
            "execution_root_reference",
            scan::<ExecutionRootEntry>(
                tx,
                "SELECT workspace_id, payload_json FROM execution_root_entries",
                id,
                |entry| (Some(&entry.workspace_id), false),
            ),
        ),
        (
            "workspace_occupancy_reference",
            scan::<WorkspaceOccupancyRecord>(
                tx,
                "SELECT workspace_id, payload_json FROM workspace_occupancies",
                id,
                |entry| (Some(&entry.workspace_id), false),
            ),
        ),
        (
            "episode_anchor_reference",
            scan::<ContextEpisodeRecord>(
                tx,
                "SELECT workspace_id, payload_json FROM context_episode_anchors",
                id,
                |entry| (Some(&entry.workspace_id), false),
            ),
        ),
        (
            "work_item_reference",
            scan_payload::<WorkItemRecord>(tx, "SELECT payload_json FROM work_items", |item| {
                item.workspace_id == id
                    || item
                        .plan_artifact
                        .as_ref()
                        .is_some_and(|artifact| artifact.workspace_id == id)
                    || item.work_refs.iter().any(|reference| {
                        reference.kind == WorkItemRefKind::Workspace
                            && (reference.ref_id == id
                                || reference.ref_id.strip_prefix("workspace:") == Some(id))
                    })
            }),
        ),
        (
            "brief_reference",
            scan_payload::<BriefRecord>(tx, "SELECT payload_json FROM briefs", |brief| {
                brief.workspace_id == id
            }),
        ),
    ];
    for (reason, check) in checks {
        match check {
            Ok(false) => {}
            Ok(true) => return Some(reason),
            Err(_) => return Some("unverifiable_workspace_references"),
        }
    }
    None
}
