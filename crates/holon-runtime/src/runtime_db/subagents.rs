//! Bounded direct-supervision discovery from committed scalar projections.
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use super::RuntimeDb;
use crate::types::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubagentCursor {
    version: u8,
    runtime_id: String,
    supervisor: String,
    supervisor_incarnation: u64,
    after: String,
    child_incarnation: u64,
    supervision_id: String,
    supervision_revision: u64,
}

// Match the canonical projection's latest-edge ordering, including closed edges.
// An older active edge must never resurrect visibility.
const CURRENT_EDGE: &str = "
    SELECT s.child_agent_id,
           COALESCE(json_extract(i.payload_json, '$.incarnation'), 1),
           s.state, i.status, json_extract(a.payload_json, '$.status'),
           s.delegated_from_task_id, t.status, s.supervision_id, s.revision
    FROM agent_supervisions s
    JOIN agent_identities i ON i.agent_id = s.child_agent_id
    LEFT JOIN agent_states a ON a.agent_id = s.child_agent_id
    LEFT JOIN tasks t ON t.task_id = s.delegated_from_task_id
         AND t.owner_agent_id = s.supervisor_agent_id
         AND t.child_agent_id = s.child_agent_id
    WHERE s.supervisor_agent_id = ?1
      AND s.state IN ('active', 'cleanup_required')
      AND i.status IN ('active', 'deleting')
      AND s.supervision_id = (
          SELECT latest.supervision_id FROM agent_supervisions latest
          WHERE latest.child_agent_id = s.child_agent_id
          ORDER BY latest.revision DESC, latest.updated_at DESC,
                   latest.supervision_id DESC LIMIT 1
      )";

struct Row {
    entry: SubagentListEntry,
    supervision_id: String,
    supervision_revision: u64,
}

fn enum_value<T: serde::de::DeserializeOwned>(value: String) -> Result<T> {
    Ok(serde_json::from_value(serde_json::Value::String(value))?)
}

fn cleanup_diagnostic(
    tx: &Transaction<'_>,
    parent: &str,
    row: &Row,
) -> Result<SubagentCleanupDiagnostic> {
    // Observations can lag activity. Bind the last observation to the current
    // identity and supervision without expanding its historical state evidence.
    let observed_since = tx
        .query_row(
            "SELECT observed_since FROM subagent_cleanup_observations
             WHERE child_agent_id = ?1 AND parent_agent_id = ?2
               AND json_extract(evidence, '$[1]') = ?3
               AND json_extract(evidence, '$[3]') = ?4
               AND json_extract(json_extract(evidence, '$[0]'), '$[0]') = ?5",
            params![
                row.entry.agent_id,
                parent,
                row.supervision_id,
                row.supervision_revision,
                row.entry.incarnation
            ],
            |r| r.get(0),
        )
        .optional()?;
    Ok(SubagentCleanupDiagnostic {
        blocker: super::reclamation::parent_cleanup_blocker_tx(tx, &row.entry.agent_id)?,
        observed_since,
    })
}

impl RuntimeDb {
    pub(crate) fn list_subagents(
        &self,
        supervisor: &str,
        limit: usize,
        cursor: Option<&str>,
        include_cleanup: bool,
    ) -> Result<SubagentListPage> {
        ensure!(
            (1..=MAX_SUBAGENT_LIST_LIMIT).contains(&limit),
            "ListSubagents limit must be between 1 and {MAX_SUBAGENT_LIST_LIMIT}"
        );
        let cursor: Option<SubagentCursor> = cursor
            .map(|encoded| -> Result<_> {
                ensure!(
                    encoded.len() <= 4096,
                    "invalid ListSubagents cursor: too long"
                );
                let payload = URL_SAFE_NO_PAD
                    .decode(encoded)
                    .context("invalid ListSubagents cursor encoding")?;
                serde_json::from_slice(&payload).context("invalid ListSubagents cursor")
            })
            .transpose()?;
        self.with_read(|connection| {
            let tx = connection.unchecked_transaction()?;
            let runtime_id = Self::runtime_id_on(&tx)?;
            let incarnation: Option<u64> = tx
                .query_row(
                    "SELECT COALESCE(json_extract(payload_json, '$.incarnation'), 1)
                     FROM agent_identities WHERE agent_id = ?1 AND status = 'active'",
                    [supervisor],
                    |r| r.get(0),
                )
                .optional()?;
            let incarnation =
                incarnation.context("ListSubagents caller identity is unavailable")?;
            if let Some(cursor) = &cursor {
                ensure!(
                    cursor.version == 1
                        && cursor.runtime_id == runtime_id
                        && cursor.supervisor == supervisor
                        && cursor.supervisor_incarnation == incarnation,
                    "invalid or foreign ListSubagents cursor"
                );
                let anchor: Option<(u64, String, u64)> = tx
                    .query_row(
                        &format!("{CURRENT_EDGE} AND s.child_agent_id = ?2"),
                        params![supervisor, cursor.after],
                        |r| Ok((r.get(1)?, r.get(7)?, r.get(8)?)),
                    )
                    .optional()?;
                ensure!(
                    anchor
                        == Some((
                            cursor.child_incarnation,
                            cursor.supervision_id.clone(),
                            cursor.supervision_revision
                        )),
                    "stale ListSubagents cursor: restart pagination without a cursor"
                );
            }
            let mut stmt = tx.prepare(&format!(
                "{CURRENT_EDGE} AND s.child_agent_id > ?2
                 ORDER BY s.child_agent_id LIMIT ?3"
            ))?;
            let rows = stmt.query_map(
                params![
                    supervisor,
                    cursor.as_ref().map_or("", |cursor| cursor.after.as_str()),
                    limit + 1
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, u64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, u64>(8)?,
                    ))
                },
            )?;
            let mut result = Vec::with_capacity(limit + 1);
            for row in rows {
                let (
                    agent_id,
                    incarnation,
                    supervision,
                    identity,
                    status,
                    task,
                    task_status,
                    id,
                    rev,
                ) = row?;
                result.push(Row {
                    entry: SubagentListEntry {
                        agent_id,
                        incarnation,
                        supervision_state: enum_value(supervision)?,
                        identity_status: enum_value(identity)?,
                        runtime_status: status.map(enum_value).transpose()?,
                        invocation_task: task
                            .map(|task_id| -> Result<_> {
                                Ok(SubagentInvocationTaskRef {
                                    task_id,
                                    status: task_status.map(enum_value).transpose()?,
                                })
                            })
                            .transpose()?,
                        cleanup: None,
                    },
                    supervision_id: id,
                    supervision_revision: rev,
                });
            }
            let has_more = result.len() > limit;
            result.truncate(limit);
            let next_cursor = if has_more {
                let last = result.last().expect("nonzero page limit");
                Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&SubagentCursor {
                    version: 1,
                    runtime_id,
                    supervisor: supervisor.into(),
                    supervisor_incarnation: incarnation,
                    after: last.entry.agent_id.clone(),
                    child_incarnation: last.entry.incarnation,
                    supervision_id: last.supervision_id.clone(),
                    supervision_revision: last.supervision_revision,
                })?))
            } else {
                None
            };
            if include_cleanup {
                for row in &mut result {
                    row.entry.cleanup = Some(cleanup_diagnostic(&tx, supervisor, row)?);
                }
            }
            Ok(SubagentListPage {
                subagents: result.into_iter().map(|row| row.entry).collect(),
                limit,
                next_cursor,
            })
        })
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
