//! Capability routing discovery; the scoped producer still performs admission.
use super::*;
use crate::types::{CallbackDeliveryMode, ExternalTriggerRecord, ExternalTriggerStatus};

pub struct ExternalTriggerTokenLocator {
    pub target_agent_id: String,
    pub external_trigger_id: String,
    pub delivery_mode: CallbackDeliveryMode,
}
pub(crate) struct ExternalTriggerTokenRecordRead {
    record: ExternalTriggerRecord,
    _locator: ExternalTriggerTokenLocator,
}
impl ExternalTriggerTokenRecordRead {
    pub(crate) fn record(&self) -> &ExternalTriggerRecord {
        &self.record
    }
    // Compatibility DTO return boundary; production ingress uses only locator.
    pub(crate) fn into_record(self) -> ExternalTriggerRecord {
        self.record
    }
}

const SELECTED: &str =
    "SELECT * FROM external_triggers WHERE token_hash=?1 AND status='active' LIMIT 1";
fn prepare_locator_tx(
    tx: &Transaction<'_>,
    token_hash: &str,
) -> Result<Option<ExternalTriggerTokenLocator>> {
    ensure!(
        token_hash.len() == 64 && token_hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "callback token hash malformed"
    );
    let row: Option<(String,String,String,String,String,String,String,String,String)> = tx
        .query_row(&format!(
            "SELECT external_trigger_id,target_agent_id,status,token_hash,json_extract(payload_json,'$.external_trigger_id'),json_extract(payload_json,'$.target_agent_id'),json_extract(payload_json,'$.status'),json_extract(payload_json,'$.token_hash'),json_extract(payload_json,'$.delivery_mode') FROM ({SELECTED})"),
            [token_hash],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?)),
        )
        .optional()?;
    let Some((id, agent, status, hash, body_id, body_agent, body_status, body_hash, mode)) = row
    else {
        return Ok(None);
    };
    ensure!(
        !id.is_empty()
            && !agent.is_empty()
            && status == "active"
            && hash == token_hash
            && body_id == id
            && body_agent == agent
            && body_status == status
            && body_hash == hash,
        "callback discovery normalized/body address differs"
    );
    let delivery_mode = match mode.as_str() {
        "enqueue_message" => CallbackDeliveryMode::EnqueueMessage,
        "wake_hint" => CallbackDeliveryMode::WakeHint,
        _ => anyhow::bail!("callback discovery delivery mode malformed"),
    };
    Ok(Some(ExternalTriggerTokenLocator {
        target_agent_id: agent,
        external_trigger_id: id,
        delivery_mode,
    }))
}
pub(crate) fn discover_external_trigger_token_tx(
    tx: &Transaction<'_>,
    token_hash: &str,
    _request: &SchedulingDomainLoadRequest,
    _ledger: &InputEvidenceBudgetLedger,
) -> Result<Option<ExternalTriggerTokenLocator>> {
    prepare_locator_tx(tx, token_hash)
}
/// Existing public Record API remains a bounded, explicitly named DTO adapter.
pub(crate) fn read_external_trigger_token_compatibility_tx(
    tx: &Transaction<'_>,
    token_hash: &str,
    _request: &SchedulingDomainLoadRequest,
    _ledger: &InputEvidenceBudgetLedger,
) -> Result<Option<ExternalTriggerTokenRecordRead>> {
    let Some(locator) = prepare_locator_tx(tx, token_hash)? else {
        return Ok(None);
    };
    let (raw,id,agent,token,hash,status,created,revoked,delivered,count):
        (String,String,String,Option<String>,String,String,String,Option<String>,Option<String>,u64)=tx.query_row(
        "SELECT payload_json,external_trigger_id,target_agent_id,trigger_url,token_hash,status,created_at,revoked_at,last_delivered_at,delivery_count FROM external_triggers WHERE external_trigger_id=?1",
        [&locator.external_trigger_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?,row.get(9)?)))?;
    let record = repositories::decode_external_trigger_payload(&raw)?;
    ensure!(
        record.external_trigger_id == id
            && id == locator.external_trigger_id
            && record.target_agent_id == agent
            && agent == locator.target_agent_id
            && record.token == token
            && record.token_hash == hash
            && hash == token_hash
            && status == "active"
            && record.status == ExternalTriggerStatus::Active
            && record.delivery_mode == locator.delivery_mode
            && record.delivery_count == count
            && repositories::timestamp(record.created_at) == created
            && record.revoked_at.map(repositories::timestamp) == revoked
            && record.last_delivered_at.map(repositories::timestamp) == delivered,
        "callback compatibility normalized/body record differs"
    );
    Ok(Some(ExternalTriggerTokenRecordRead {
        record,
        _locator: locator,
    }))
}
