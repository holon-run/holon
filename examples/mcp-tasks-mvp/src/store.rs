use std::path::Path;
use std::sync::Mutex;

use anyhow::Result;
use chrono::Utc;
use rmcp::model::{DetailedTask, Task, TaskPayload, TaskStatus};
use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::WatchArgs;

// This is fixture-owned storage, not Holon's wait/task ledger.
pub struct Store(Mutex<Connection>);

#[derive(Debug)]
pub struct RequestConflict;

impl std::fmt::Display for RequestConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("request_key already belongs to a different request")
    }
}

impl std::error::Error for RequestConflict {}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS tasks (
                 id TEXT PRIMARY KEY,
                 request_key TEXT NOT NULL UNIQUE,
                 args TEXT NOT NULL,
                 detail TEXT NOT NULL,
                 deadline_ms INTEGER NOT NULL
             );",
        )?;
        Ok(Self(Mutex::new(connection)))
    }

    pub fn create(&self, args: &WatchArgs) -> Result<(Task, bool)> {
        let mut connection = self.0.lock().unwrap();
        let tx = connection.transaction()?;
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT args, detail FROM tasks WHERE request_key = ?",
                [&args.request_key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((original, detail)) = existing {
            if serde_json::from_str::<WatchArgs>(&original)? != *args {
                return Err(RequestConflict.into());
            }
            return Ok((serde_json::from_str::<DetailedTask>(&detail)?.task, false));
        }
        let now = Utc::now();
        let task = Task::new(
            Uuid::new_v4().to_string(),
            TaskStatus::Working,
            now.to_rfc3339(),
            now.to_rfc3339(),
        )
        .with_poll_interval_ms(crate::POLL_MS);
        // ttl_ms remains null: results are retained until this experiment's DB
        // is removed. timeout_ms bounds observation, not result retention.
        let detail = DetailedTask::new(task.clone(), TaskPayload::Working);
        tx.execute(
            "INSERT INTO tasks VALUES (?, ?, ?, ?, ?)",
            params![
                task.task_id,
                args.request_key,
                serde_json::to_string(args)?,
                serde_json::to_string(&detail)?,
                now.timestamp_millis() + args.timeout_ms as i64,
            ],
        )?;
        tx.commit()?;
        Ok((task, true))
    }

    pub fn get(&self, id: &str) -> Result<DetailedTask> {
        let connection = self.0.lock().unwrap();
        let text: String =
            connection.query_row("SELECT detail FROM tasks WHERE id = ?", [id], |row| {
                row.get(0)
            })?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn pending(&self) -> Result<Vec<(String, WatchArgs, i64)>> {
        let connection = self.0.lock().unwrap();
        let mut query = connection.prepare("SELECT id, args, detail, deadline_ms FROM tasks")?;
        let rows = query.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        let mut pending = Vec::new();
        for row in rows {
            let (id, args, detail, deadline) = row?;
            if !serde_json::from_str::<DetailedTask>(&detail)?
                .status()
                .is_terminal()
            {
                pending.push((id, serde_json::from_str(&args)?, deadline));
            }
        }
        Ok(pending)
    }

    pub fn deadline(&self, id: &str) -> Result<i64> {
        Ok(self.0.lock().unwrap().query_row(
            "SELECT deadline_ms FROM tasks WHERE id = ?",
            [id],
            |row| row.get(0),
        )?)
    }

    pub fn finish(&self, id: &str, payload: TaskPayload) -> Result<()> {
        let mut connection = self.0.lock().unwrap();
        let tx = connection.transaction()?;
        let text: String = tx.query_row("SELECT detail FROM tasks WHERE id = ?", [id], |row| {
            row.get(0)
        })?;
        let mut detail: DetailedTask = serde_json::from_str(&text)?;
        // Cancellation/completion compete in one transaction. A late worker
        // must never overwrite a terminal result.
        if detail.status().is_terminal() {
            return Ok(());
        }
        detail.task.last_updated_at = Utc::now().to_rfc3339();
        detail = DetailedTask::new(detail.task, payload);
        tx.execute(
            "UPDATE tasks SET detail = ? WHERE id = ?",
            params![serde_json::to_string(&detail)?, id],
        )?;
        tx.commit()?;
        Ok(())
    }
}
