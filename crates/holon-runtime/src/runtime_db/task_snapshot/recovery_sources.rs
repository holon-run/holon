//! Recovery observations are selected by the original finite scheduler request.
use super::*;
use crate::{
    runtime::task_reads::TaskRecoverySourceObservation,
    runtime_db::task_result_settlement::{observe_recovery_source_tx, TaskResultSettlementRecord},
    types::MessageEnvelope,
};

pub(super) fn observe_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    records: &[Arc<QualifiedTaskFact>],
) -> Result<BTreeMap<String, TaskRecoverySourceObservation>> {
    let mut observations = BTreeMap::new();
    if request.capture.recovery_source_ids.is_empty() {
        return Ok(observations);
    }
    let now = request
        .recovery_at
        .context("Task recovery selectors require a frozen recovery_at")?;
    let paused: Vec<&TaskResultSettlementRecord> = records
        .iter()
        .filter_map(|fact| match &fact.fact {
            CanonicalTaskFact::ResultSettlement(record) if record.recovery_paused_at.is_some() => {
                Some(record)
            }
            _ => None,
        })
        .collect();
    for source_id in &request.capture.recovery_source_ids {
        const SOURCE: &str = "FROM messages m
          WHERE m.agent_id=?1 AND m.identity_incarnation=?2 AND m.message_id=?3
            AND m.input_evidence_revision>0 AND m.evidence_id=?3
            AND NOT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones p
              WHERE p.agent_id=m.agent_id AND p.identity_incarnation=m.identity_incarnation
                AND p.family='message' AND p.record_id=m.evidence_id)";
        let raw: Option<String> = tx
            .query_row(
                &format!("SELECT m.payload_json {SOURCE}"),
                params![scope.agent_id, scope.identity_incarnation, source_id],
                |row| row.get(0),
            )
            .optional()?;
        // An unavailable selector is not a negative predicate observation.
        // Reject preparation instead of returning incomplete recovery coverage.
        let raw = raw
            .ok_or_else(|| TaskReadError::IncompleteRecoverySource(source_id.clone()))
            .with_context(|| {
                format!(
                    "Task recovery source {source_id} is missing or unavailable in its canonical scope"
                )
            })?;
        let source: MessageEnvelope = serde_json::from_str(&raw)?;
        ensure!(
            source.id == *source_id && source.agent_id == scope.agent_id,
            "Task recovery source projection differs"
        );
        let observation = observe_recovery_source_tx(tx, &source, &paused, now)?;
        observations.insert(source.id, observation);
    }
    Ok(observations)
}
