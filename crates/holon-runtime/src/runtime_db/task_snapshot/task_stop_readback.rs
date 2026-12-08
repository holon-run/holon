//! Bounded canonical SQL readback for an original TaskStop transaction.
use super::*;

pub(crate) struct PreparedTaskSqlReadback {
    pub task: crate::types::TaskRecord,
    pub content_digest: String,
    pub projection_digest: String,
}

pub(crate) fn prepare_task_sql_readback_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    id: &str,
) -> Result<PreparedTaskSqlReadback> {
    let stored = stored_on(tx, &scope.agent_id, &TaskKey::new(TaskFamily::Task, id))?
        .context("TaskStop actual canonical Task missing")?;
    let content_digest = stored.digest();
    let CanonicalTaskFact::Task(task) = stored.fact else {
        anyhow::bail!("TaskStop SQL readback family differs")
    };
    Ok(PreparedTaskSqlReadback {
        task,
        content_digest,
        projection_digest: stored.projection_digest,
    })
}
