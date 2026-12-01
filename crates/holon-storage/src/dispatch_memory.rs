//! Dispatch Memory checkpoint rows on the caller's SQLite view.

use anyhow::Result;
use holon_domain::{EpisodeMemoryInvocation, EpisodeMemoryKey, InputEvidenceScope};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub struct CheckpointRow {
    pub invocation: EpisodeMemoryInvocation,
    pub state: String,
    pub seed_digest: String,
    pub record_digest: String,
    pub payload_json: String,
}

pub fn load_checkpoint_on(
    connection: &Connection,
    key: &EpisodeMemoryKey,
) -> Result<Option<CheckpointRow>> {
    let columns = connection
        .query_row(
            "SELECT source_message_id, turn_index, state, seed_digest, record_digest,
                    length(CAST(payload_json AS BLOB))
             FROM dispatch_memory_checkpoints
             WHERE agent_id = ?1 AND identity_incarnation = ?2 AND turn_id = ?3",
            params![
                key.agent_id,
                key.identity_incarnation,
                key.actual_dispatch_turn_id
            ],
            |row| {
                Ok((
                    EpisodeMemoryInvocation {
                        message_id: row.get(0)?,
                        turn_index: row.get(1)?,
                    },
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get::<_, usize>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((invocation, state, seed_digest, record_digest, _bytes)) = columns else {
        return Ok(None);
    };
    let payload_json = connection.query_row(
        "SELECT payload_json FROM dispatch_memory_checkpoints
         WHERE agent_id = ?1 AND identity_incarnation = ?2 AND turn_id = ?3",
        params![
            key.agent_id,
            key.identity_incarnation,
            key.actual_dispatch_turn_id
        ],
        |row| row.get(0),
    )?;
    Ok(Some(CheckpointRow {
        invocation,
        state,
        seed_digest,
        record_digest,
        payload_json,
    }))
}

/// Upsert the mutable fields of an already validated checkpoint.
pub fn write_checkpoint_tx(
    tx: &Transaction<'_>,
    key: &EpisodeMemoryKey,
    invocation: &EpisodeMemoryInvocation,
    state: &str,
    seed_digest: &str,
    record_digest: &str,
    payload_json: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO dispatch_memory_checkpoints (
           agent_id, identity_incarnation, turn_id, source_message_id, turn_index,
           state, seed_digest, record_digest, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(agent_id, identity_incarnation, turn_id) DO UPDATE SET
           state = excluded.state, record_digest = excluded.record_digest,
           payload_json = excluded.payload_json",
        params![
            key.agent_id,
            key.identity_incarnation,
            key.actual_dispatch_turn_id,
            invocation.message_id,
            invocation.turn_index,
            state,
            seed_digest,
            record_digest,
            payload_json,
        ],
    )?;
    Ok(())
}

/// Inventory includes completed checkpoint addresses.
pub fn has_dispatch_memory_checkpoint_on(
    connection: &Connection,
    scope: &InputEvidenceScope,
    turn_id: &str,
) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM dispatch_memory_checkpoints
         WHERE agent_id = ?1 AND identity_incarnation = ?2 AND turn_id = ?3)",
        params![scope.agent_id, scope.identity_incarnation, turn_id],
        |row| row.get(0),
    )?)
}

pub fn has_unfinished_checkpoint_on(
    connection: &Connection,
    scope: &InputEvidenceScope,
) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM dispatch_memory_checkpoints
         WHERE agent_id = ?1 AND identity_incarnation = ?2 AND state != 'done')",
        params![scope.agent_id, scope.identity_incarnation],
        |row| row.get(0),
    )?)
}

pub fn has_checkpoint_for_source_on(
    connection: &Connection,
    agent_id: &str,
    turn_id: &str,
    source_message_id: &str,
) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM dispatch_memory_checkpoints
         WHERE agent_id = ?1 AND turn_id = ?2 AND source_message_id = ?3)",
        params![agent_id, turn_id, source_message_id],
        |row| row.get(0),
    )?)
}

pub fn checkpoint_invocation_on(
    connection: &Connection,
    key: &EpisodeMemoryKey,
) -> Result<Option<EpisodeMemoryInvocation>> {
    Ok(connection
        .query_row(
            "SELECT source_message_id, turn_index FROM dispatch_memory_checkpoints
             WHERE agent_id = ?1 AND identity_incarnation = ?2 AND turn_id = ?3",
            params![
                key.agent_id,
                key.identity_incarnation,
                key.actual_dispatch_turn_id
            ],
            |row| {
                Ok(EpisodeMemoryInvocation {
                    message_id: row.get(0)?,
                    turn_index: row.get(1)?,
                })
            },
        )
        .optional()?)
}

pub fn checkpoint_material_on(
    connection: &Connection,
    key: &EpisodeMemoryKey,
) -> Result<(usize, usize)> {
    let args = params![
        key.agent_id,
        key.identity_incarnation,
        key.actual_dispatch_turn_id
    ];
    let bytes = connection.query_row(
        "SELECT length(CAST(payload_json AS BLOB)) FROM dispatch_memory_checkpoints
         WHERE agent_id = ?1 AND identity_incarnation = ?2 AND turn_id = ?3",
        args,
        |row| row.get(0),
    )?;
    let members = connection.query_row(
        "SELECT COUNT(*) FROM dispatch_memory_checkpoints c,
                json_each(json_extract(c.payload_json, '$.obligation.members'))
         WHERE c.agent_id = ?1 AND c.identity_incarnation = ?2 AND c.turn_id = ?3",
        args,
        |row| row.get(0),
    )?;
    Ok((bytes, members))
}

/// Only one original receipt is materialized at a time by the caller.
pub fn max_checkpoint_receipt_bytes_on(
    connection: &Connection,
    key: &EpisodeMemoryKey,
) -> Result<usize> {
    Ok(connection.query_row(
        "SELECT COALESCE(MAX(length(CAST(r.prepared_json AS BLOB)) +
                             length(CAST(r.outcome_json AS BLOB))), 0)
         FROM input_mutation_receipts r WHERE r.command_nonce IN (
           SELECT json_extract(c.payload_json, '$.original_start.command_nonce')
           FROM dispatch_memory_checkpoints c
           WHERE c.agent_id = ?1 AND c.identity_incarnation = ?2 AND c.turn_id = ?3
           UNION ALL
           SELECT json_extract(j.value, '$.original.command_nonce')
           FROM dispatch_memory_checkpoints c,
                json_each(json_extract(c.payload_json, '$.obligation.members')) j
           WHERE c.agent_id = ?1 AND c.identity_incarnation = ?2 AND c.turn_id = ?3
         )",
        params![
            key.agent_id,
            key.identity_incarnation,
            key.actual_dispatch_turn_id
        ],
        |row| row.get(0),
    )?)
}

/// Old databases can predate these tables. Retention must validate each
/// excluded handoff before releasing its checkpoint's roots.
pub fn unfinished_retention_material_on(connection: &Connection) -> Result<Option<(usize, usize)>> {
    let table_exists = |table: &str| {
        connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [table],
            |row| row.get::<_, bool>(0),
        )
    };
    if !table_exists("dispatch_memory_checkpoints")? {
        return Ok(None);
    }
    let sql = if table_exists("dispatch_memory_retired_handoffs")? {
        "SELECT COUNT(*), COALESCE(SUM(length(CAST(c.payload_json AS BLOB))), 0)
         FROM dispatch_memory_checkpoints c WHERE c.state != 'done'
           AND NOT EXISTS(SELECT 1 FROM dispatch_memory_retired_handoffs h
             WHERE h.agent_id = c.agent_id AND h.identity_incarnation = c.identity_incarnation
               AND h.turn_id = c.turn_id)"
    } else {
        "SELECT COUNT(*), COALESCE(SUM(length(CAST(payload_json AS BLOB))), 0)
         FROM dispatch_memory_checkpoints WHERE state != 'done'"
    };
    Ok(Some(connection.query_row(sql, [], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?))
}

pub fn visit_unfinished_checkpoints_on(
    connection: &Connection,
    visit: &mut dyn FnMut(EpisodeMemoryKey, EpisodeMemoryInvocation) -> Result<()>,
) -> Result<()> {
    let mut statement = connection.prepare(
        "SELECT agent_id, identity_incarnation, turn_id, source_message_id, turn_index
         FROM dispatch_memory_checkpoints WHERE state != 'done'
         ORDER BY agent_id, identity_incarnation, turn_index, turn_id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        visit(
            EpisodeMemoryKey {
                agent_id: row.get(0)?,
                identity_incarnation: row.get(1)?,
                actual_dispatch_turn_id: row.get(2)?,
            },
            EpisodeMemoryInvocation {
                message_id: row.get(3)?,
                turn_index: row.get(4)?,
            },
        )?;
    }
    Ok(())
}

const BINDING_HEADER_JSON: &str = "json_object('key',json_extract(payload_json,'$.start.key'),
      'invocation',json_extract(payload_json,'$.start.invocation'),
      'source_sequence',json_extract(payload_json,'$.start.source_sequence'),
      'source_kind',json_extract(payload_json,'$.start.source_kind'),
      'digest',json_extract(payload_json,'$.start.digest'),
      'original_start',json_extract(payload_json,'$.original_start'))";

const RETIRED_HEADER_JSON: &str = "json_object('key',json_extract(payload_json,'$.start.key'),
      'invocation',json_extract(payload_json,'$.start.invocation'),
      'digest',json_extract(payload_json,'$.start.digest'),
      'source_sequence',json_extract(payload_json,'$.start.source_sequence'),
      'original_start',json_extract(payload_json,'$.original_start'))";

pub struct CheckpointHeaderRow {
    pub invocation: EpisodeMemoryInvocation,
    pub seed_digest: String,
    pub state: String,
    pub payload_state: String,
    pub header_json: String,
}

fn header_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CheckpointHeaderRow> {
    Ok(CheckpointHeaderRow {
        invocation: EpisodeMemoryInvocation {
            message_id: row.get(0)?,
            turn_index: row.get(1)?,
        },
        seed_digest: row.get(2)?,
        state: row.get(3)?,
        payload_state: row.get(4)?,
        header_json: row.get(5)?,
    })
}

pub fn binding_header_material_on(
    connection: &Connection,
    key: &EpisodeMemoryKey,
) -> Result<Option<(String, usize)>> {
    Ok(connection
        .query_row(
            &format!(
                "SELECT state, CASE WHEN state = 'done' THEN length(CAST(payload_json AS BLOB))
                    ELSE length(CAST({BINDING_HEADER_JSON} AS BLOB)) END
                 FROM dispatch_memory_checkpoints
                 WHERE agent_id = ?1 AND identity_incarnation = ?2 AND turn_id = ?3"
            ),
            params![
                key.agent_id,
                key.identity_incarnation,
                key.actual_dispatch_turn_id
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

pub fn load_binding_header_on(
    connection: &Connection,
    key: &EpisodeMemoryKey,
) -> Result<CheckpointHeaderRow> {
    Ok(connection.query_row(
        &format!(
            "SELECT source_message_id, turn_index, seed_digest, state,
                    json_extract(payload_json, '$.state'), {BINDING_HEADER_JSON}
             FROM dispatch_memory_checkpoints
             WHERE agent_id = ?1 AND identity_incarnation = ?2 AND turn_id = ?3"
        ),
        params![
            key.agent_id,
            key.identity_incarnation,
            key.actual_dispatch_turn_id
        ],
        header_row,
    )?)
}

pub fn retired_header_bytes_on(connection: &Connection, key: &EpisodeMemoryKey) -> Result<usize> {
    Ok(connection.query_row(
        &format!(
            "SELECT length(CAST({RETIRED_HEADER_JSON} AS BLOB)) FROM dispatch_memory_checkpoints
             WHERE agent_id = ?1 AND identity_incarnation = ?2 AND turn_id = ?3"
        ),
        params![
            key.agent_id,
            key.identity_incarnation,
            key.actual_dispatch_turn_id
        ],
        |row| row.get(0),
    )?)
}

pub fn load_retired_header_on(
    connection: &Connection,
    key: &EpisodeMemoryKey,
) -> Result<(CheckpointHeaderRow, String)> {
    Ok(connection.query_row(
        &format!(
            "SELECT source_message_id, turn_index, seed_digest, state,
                    json_extract(payload_json, '$.state'), {RETIRED_HEADER_JSON}, record_digest
             FROM dispatch_memory_checkpoints
             WHERE agent_id = ?1 AND identity_incarnation = ?2 AND turn_id = ?3"
        ),
        params![
            key.agent_id,
            key.identity_incarnation,
            key.actual_dispatch_turn_id
        ],
        |row| Ok((header_row(row)?, row.get(6)?)),
    )?)
}

pub fn startup_checkpoint_address_material_on(
    connection: &Connection,
    scope: &InputEvidenceScope,
) -> Result<(usize, usize)> {
    Ok(connection.query_row(
        "SELECT COUNT(*), COALESCE(SUM(length(CAST(c.agent_id AS BLOB)) +
           length(CAST(c.turn_id AS BLOB)) + length(CAST(c.source_message_id AS BLOB)) + 96), 0)
         FROM dispatch_memory_checkpoints c
         WHERE c.agent_id = ?1 AND c.identity_incarnation = ?2 AND c.state != 'done'
           AND NOT EXISTS(SELECT 1 FROM dispatch_memory_retired_handoffs h
             WHERE h.agent_id = c.agent_id AND h.identity_incarnation = c.identity_incarnation
               AND h.turn_id = c.turn_id)",
        params![scope.agent_id, scope.identity_incarnation],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

pub fn visit_startup_checkpoint_addresses_on(
    connection: &Connection,
    scope: &InputEvidenceScope,
    visit: &mut dyn FnMut(String, EpisodeMemoryInvocation) -> Result<()>,
) -> Result<()> {
    let mut statement = connection.prepare(
        "SELECT turn_id, source_message_id, turn_index FROM dispatch_memory_checkpoints c
         WHERE c.agent_id = ?1 AND c.identity_incarnation = ?2 AND c.state != 'done'
           AND NOT EXISTS(SELECT 1 FROM dispatch_memory_retired_handoffs h
             WHERE h.agent_id = c.agent_id AND h.identity_incarnation = c.identity_incarnation
               AND h.turn_id = c.turn_id)
         ORDER BY c.turn_index, c.turn_id",
    )?;
    let mut rows = statement.query(params![scope.agent_id, scope.identity_incarnation])?;
    while let Some(row) = rows.next()? {
        visit(
            row.get(0)?,
            EpisodeMemoryInvocation {
                message_id: row.get(1)?,
                turn_index: row.get(2)?,
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
