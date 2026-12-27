//! SQLite-backed workspace registry material and shared publication state.

use std::{collections::BTreeMap, path::Path};

use anyhow::{ensure, Context, Result};
use holon_domain::execution_types::ExecutionRootRef;
use holon_domain::{ExecutionRootEntry, WorkspaceEntry};
use rusqlite::{Connection, Transaction};

type Observed<T> = std::result::Result<T, String>;
type ObservedRoots = Observed<Vec<ExecutionRootRef>>;

pub struct WorkspaceContext {
    entries: BTreeMap<String, Observed<WorkspaceEntry>>,
    roots: BTreeMap<String, ObservedRoots>,
}

#[derive(Default)]
pub enum WorkspaceContextPublication {
    #[default]
    Uninitialized,
    Ready(WorkspaceContext),
    NeedsReload,
}

pub enum WorkspaceContextChange {
    Entry(WorkspaceEntry),
    RekeyEntry {
        old_workspace_id: String,
        entry: WorkspaceEntry,
    },
    Roots(Vec<(String, Option<ObservedRoots>)>),
}

impl WorkspaceContext {
    pub fn load(connection: &Connection) -> Result<Self> {
        let mut entries = BTreeMap::new();
        let mut statement =
            connection.prepare("SELECT workspace_id, payload_json FROM workspace_entries")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let workspace_id: String = row.get(0)?;
            let entry = (|| {
                let entry = decode_workspace_entry_payload(row.get_ref(1)?.as_str()?)?;
                ensure!(
                    entry.workspace_id == workspace_id,
                    "context workspace projection mismatch"
                );
                Ok(entry)
            })();
            entries.insert(
                workspace_id,
                entry.map_err(|error: anyhow::Error| error.to_string()),
            );
        }
        Ok(Self {
            entries,
            roots: load_roots(connection, None)?,
        })
    }

    pub fn anchor(&self, workspace_id: &str) -> Result<Option<&Path>> {
        Ok(self
            .entry(workspace_id)?
            .map(|entry| entry.workspace_anchor.as_path()))
    }

    pub fn entry(&self, workspace_id: &str) -> Result<Option<&WorkspaceEntry>> {
        self.entries
            .get(workspace_id)
            .map(|entry| entry.as_ref().map_err(|error| anyhow::anyhow!("{error}")))
            .transpose()
    }

    pub fn roots(&self, workspace_id: &str) -> Result<&[ExecutionRootRef]> {
        self.roots.get(workspace_id).map_or(Ok(&[]), |roots| {
            roots
                .as_ref()
                .map(Vec::as_slice)
                .map_err(|error| anyhow::anyhow!("{error}"))
        })
    }

    pub fn apply(&mut self, change: WorkspaceContextChange) {
        match change {
            WorkspaceContextChange::Entry(entry) => {
                self.entries.insert(entry.workspace_id.clone(), Ok(entry));
            }
            WorkspaceContextChange::RekeyEntry {
                old_workspace_id,
                entry,
            } => {
                self.entries.remove(&old_workspace_id);
                self.entries.insert(entry.workspace_id.clone(), Ok(entry));
            }
            WorkspaceContextChange::Roots(workspaces) => {
                for (workspace_id, roots) in workspaces {
                    if let Some(roots) = roots {
                        self.roots.insert(workspace_id, roots);
                    } else {
                        self.roots.remove(&workspace_id);
                    }
                }
            }
        }
    }
}

impl WorkspaceContextChange {
    pub fn roots(
        tx: &Transaction<'_>,
        workspace_id: &str,
        previous_workspace_id: Option<&str>,
    ) -> Result<Self> {
        let workspaces = std::iter::once(workspace_id)
            .chain(previous_workspace_id.filter(|id| *id != workspace_id))
            .map(|id| Ok((id.to_owned(), load_roots(tx, Some(id))?.remove(id))))
            .collect::<Result<_>>()?;
        Ok(Self::Roots(workspaces))
    }
}

fn load_roots(
    connection: &Connection,
    workspace_id: Option<&str>,
) -> Result<BTreeMap<String, ObservedRoots>> {
    let sql = if workspace_id.is_some() {
        "SELECT workspace_id, payload_json FROM execution_root_entries
         WHERE workspace_id = ?1 AND removed_at IS NULL
         ORDER BY created_at ASC, rowid ASC"
    } else {
        "SELECT workspace_id, payload_json FROM execution_root_entries
         WHERE removed_at IS NULL
         ORDER BY workspace_id, created_at ASC, rowid ASC"
    };
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query(rusqlite::params_from_iter(workspace_id))?;
    let mut roots = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let workspace_id: String = row.get(0)?;
        let view = roots
            .entry(workspace_id.clone())
            .or_insert_with(|| Ok(Vec::new()));
        let Ok(refs) = view else {
            continue;
        };
        let root: Result<_> = (|| {
            let entry = decode_execution_root_entry_payload(row.get_ref(1)?.as_str()?)?;
            ensure!(
                entry.workspace_id == workspace_id && entry.removed_at.is_none(),
                "context execution root workspace projection mismatch"
            );
            Ok(ExecutionRootRef {
                execution_root_id: entry.execution_root_id,
                workspace_id: entry.workspace_id,
                filesystem_path: entry.filesystem_path,
            })
        })();
        match root {
            Ok(root) => refs.push(root),
            Err(error) => *view = Err(error.to_string()),
        }
    }
    Ok(roots)
}

pub fn workspace_entries_on(connection: &Connection) -> Result<Vec<WorkspaceEntry>> {
    let mut statement = connection.prepare(
        "SELECT payload_json
         FROM workspace_entries
         ORDER BY updated_at DESC, created_at DESC, workspace_id ASC",
    )?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut records: Vec<_> = rows
        .map(|row| decode_workspace_entry_payload(&row?))
        .collect::<Result<_>>()?;
    records.reverse();
    Ok(records)
}

pub fn active_execution_roots_on(
    connection: &Connection,
    workspace_id: &str,
) -> Result<Vec<ExecutionRootEntry>> {
    let mut statement = connection.prepare(
        "SELECT payload_json FROM execution_root_entries
             WHERE workspace_id = ?1 AND removed_at IS NULL
             ORDER BY created_at ASC",
    )?;
    let rows = statement.query_map([workspace_id], |row| row.get::<_, String>(0))?;
    rows.map(|row| decode_execution_root_entry_payload(&row?))
        .collect()
}

pub fn decode_workspace_entry_payload(payload: &str) -> Result<WorkspaceEntry> {
    serde_json::from_str(payload).context("decoding workspace entry payload from runtime db")
}

/// Load referenced registry entries on a caller's read view, without consulting
/// the workspace publication or loading unrelated execution roots.
pub fn workspace_entries_for_ids(
    connection: &Connection,
    ids: &std::collections::BTreeSet<&str>,
) -> Result<BTreeMap<String, WorkspaceEntry>> {
    let mut entries = BTreeMap::new();
    if ids.is_empty() {
        return Ok(entries);
    }
    let ids_json = serde_json::to_string(ids)?;
    let mut statement = connection.prepare(
        "SELECT workspace_id, payload_json FROM workspace_entries
         WHERE workspace_id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut rows = statement.query([ids_json])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let entry = decode_workspace_entry_payload(row.get_ref(1)?.as_str()?)
            .with_context(|| format!("unreadable roster workspace {id}"))?;
        ensure!(
            entry.workspace_id == id,
            "roster workspace projection mismatch for {id}"
        );
        entries.insert(id, entry);
    }
    Ok(entries)
}

pub fn decode_execution_root_entry_payload(payload: &str) -> Result<ExecutionRootEntry> {
    serde_json::from_str(payload).context("decoding execution root entry payload from runtime db")
}

/// Load only the `execution_root_entries` rows visible to `(agent_id,
/// identity_incarnation)` on an open read snapshot (#5981).
///
/// Visibility is strictly:
/// `attached_workspaces.contains(&entry.workspace_id)` OR
/// `(worktree.registered_by_agent_id == Some(agent_id) &&
///   worktree.registered_by_incarnation == Some(identity_incarnation))`.
///
/// `active_projection` (`(active.workspace_id, active.execution_root_id)`) is
/// never a third visibility grant: when `include_removed == false`, it only
/// exempts that exact `(workspace_id, execution_root_id)` row from the
/// `removed_at IS NULL` filter if the row already satisfies the strict
/// visibility rule above.
///
/// Fail-closed behavior:
/// - Any row in `execution_root_entries` whose `payload_json` is invalid JSON,
///   not a JSON object, has a non-object `worktree`, or has a non-string
///   `worktree.registered_by_agent_id` is detected via
///   `idx_execution_root_entries_malformed` and fails the read rather than
///   being silently skipped. (Field-level serde drift inside unrelated valid
///   JSON object rows owned by other workspaces and other registrars is outside
///   this scoped read's visibility domain.)
/// - Every candidate row is deduplicated by `execution_root_id` before JSON
///   decoding, decoded strictly, and checked against its normalized columns.
pub fn visible_execution_roots_for_workspace_state_on(
    connection: &Connection,
    agent_id: &str,
    identity_incarnation: u64,
    attached_workspaces: &[String],
    active_projection: Option<(&str, &str)>,
    include_removed: bool,
) -> Result<Vec<ExecutionRootEntry>> {
    use rusqlite::{params, OptionalExtension};
    use std::collections::HashSet;

    if let Some((malformed_id, malformed_payload)) = connection
        .query_row(
            "SELECT execution_root_id, payload_json
             FROM execution_root_entries
             WHERE CASE
                     WHEN json_valid(payload_json) THEN
                       json_type(payload_json) != 'object'
                       OR (
                         json_extract(payload_json, '$.worktree') IS NOT NULL
                         AND json_type(payload_json, '$.worktree') != 'object'
                       )
                       OR (
                         json_extract(payload_json, '$.worktree.registered_by_agent_id') IS NOT NULL
                         AND json_type(payload_json, '$.worktree.registered_by_agent_id') != 'text'
                       )
                     ELSE 1
                   END
             LIMIT 1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
    {
        let _ = decode_execution_root_entry_payload(&malformed_payload)
            .with_context(|| format!("malformed execution_root_entries row {malformed_id}"))?;
        anyhow::bail!("malformed execution_root_entries payload for {malformed_id}");
    }

    let mut candidates: BTreeMap<String, (String, bool, String)> = BTreeMap::new();

    if !attached_workspaces.is_empty() {
        let attached_json = serde_json::to_string(attached_workspaces)?;
        let sql = if include_removed {
            "SELECT execution_root_id, workspace_id, removed_at IS NOT NULL, payload_json
             FROM execution_root_entries
             WHERE workspace_id IN (SELECT value FROM json_each(?1))"
        } else {
            "SELECT execution_root_id, workspace_id, removed_at IS NOT NULL, payload_json
             FROM execution_root_entries
             WHERE workspace_id IN (SELECT value FROM json_each(?1))
               AND removed_at IS NULL"
        };
        let mut stmt = connection.prepare(sql)?;
        let mut rows = stmt.query([attached_json])?;
        while let Some(row) = rows.next()? {
            let root_id: String = row.get(0)?;
            let ws_id: String = row.get(1)?;
            let is_removed: bool = row.get(2)?;
            let payload: String = row.get(3)?;
            candidates.insert(root_id, (ws_id, is_removed, payload));
        }
    }

    {
        let sql = if include_removed {
            "SELECT execution_root_id, workspace_id, removed_at IS NOT NULL, payload_json
             FROM execution_root_entries
             WHERE CASE
                     WHEN json_valid(payload_json) THEN
                       json_extract(payload_json, '$.worktree.registered_by_agent_id') IS NOT NULL
                     ELSE 0
                   END
               AND (CASE
                     WHEN json_valid(payload_json) THEN
                       json_extract(payload_json, '$.worktree.registered_by_agent_id')
                     ELSE NULL
                   END) = ?1"
        } else {
            "SELECT execution_root_id, workspace_id, removed_at IS NOT NULL, payload_json
             FROM execution_root_entries
             WHERE CASE
                     WHEN json_valid(payload_json) THEN
                       json_extract(payload_json, '$.worktree.registered_by_agent_id') IS NOT NULL
                     ELSE 0
                   END
               AND (CASE
                     WHEN json_valid(payload_json) THEN
                       json_extract(payload_json, '$.worktree.registered_by_agent_id')
                     ELSE NULL
                   END) = ?1
               AND removed_at IS NULL"
        };
        let mut stmt = connection.prepare(sql)?;
        let mut rows = stmt.query([agent_id])?;
        while let Some(row) = rows.next()? {
            let root_id: String = row.get(0)?;
            if candidates.contains_key(&root_id) {
                continue;
            }
            let ws_id: String = row.get(1)?;
            let is_removed: bool = row.get(2)?;
            let payload: String = row.get(3)?;
            candidates.insert(root_id, (ws_id, is_removed, payload));
        }
    }

    if !include_removed {
        if let Some((active_workspace_id, active_execution_root_id)) = active_projection {
            if !candidates.contains_key(active_execution_root_id) {
                if let Some((root_id, ws_id, is_removed, payload)) = connection
                    .query_row(
                        "SELECT execution_root_id, workspace_id, removed_at IS NOT NULL, payload_json
                         FROM execution_root_entries
                         WHERE execution_root_id = ?1 AND workspace_id = ?2",
                        params![active_execution_root_id, active_workspace_id],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, bool>(2)?,
                                row.get::<_, String>(3)?,
                            ))
                        },
                    )
                    .optional()?
                {
                    candidates.insert(root_id, (ws_id, is_removed, payload));
                }
            }
        }
    }

    let attached_set: HashSet<&str> = attached_workspaces.iter().map(String::as_str).collect();
    let mut visible = Vec::with_capacity(candidates.len());
    for (col_root_id, (col_ws_id, col_removed, payload)) in candidates {
        let entry = decode_execution_root_entry_payload(&payload).with_context(|| {
            format!("decoding candidate execution_root_entries row {col_root_id}")
        })?;
        ensure!(
            entry.execution_root_id == col_root_id
                && entry.workspace_id == col_ws_id
                && entry.removed_at.is_some() == col_removed,
            "execution_root_entries column/payload projection mismatch for {col_root_id}"
        );
        let is_visible = attached_set.contains(entry.workspace_id.as_str())
            || entry.worktree.as_ref().is_some_and(|tree| {
                tree.registered_by_agent_id.as_deref() == Some(agent_id)
                    && tree.registered_by_incarnation == Some(identity_incarnation)
            });
        if !is_visible {
            continue;
        }
        if !include_removed && entry.removed_at.is_some() {
            let is_active_pair = active_projection.is_some_and(|(active_ws, active_root)| {
                entry.workspace_id == active_ws && entry.execution_root_id == active_root
            });
            if !is_active_pair {
                continue;
            }
        }
        visible.push(entry);
    }
    Ok(visible)
}

#[cfg(test)]
mod tests;
