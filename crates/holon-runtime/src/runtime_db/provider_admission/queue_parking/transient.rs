//! Attribution for a copied local deadline. Missing or stale evidence is
//! never a reason to move an existing parking or replenish an epoch.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct TransientParking {
    copy: admission::TransientCopy,
    candidate: String,
}

fn fingerprint(scopes: &[ProviderAdmissionScope]) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(scopes)?)))
}

impl TransientParking {
    pub(crate) fn from_block(
        blocked: ProviderAdmissionBlocked,
        scopes: &[ProviderAdmissionScope],
    ) -> Result<Option<Self>> {
        let Some(copy) = blocked.transient else {
            return Ok(None);
        };
        Ok(Some(Self {
            copy,
            candidate: fingerprint(scopes)?,
        }))
    }
}

#[derive(Serialize, Deserialize)]
struct Evidence {
    parking: ProviderQueueParking,
    revision: i64,
    source: TransientParking,
}

fn prefix(agent: &str) -> String {
    format!("provider:parking:v1:{:x}:", Sha256::digest(agent))
}

fn key(agent: &str, message: &str) -> String {
    format!("{}{:x}", prefix(agent), Sha256::digest(message))
}

pub(super) fn clear_copy(tx: &Transaction<'_>, agent: &str, message: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM runtime_metadata WHERE key = ?1",
        [key(agent, message)],
    )?;
    Ok(())
}

pub(super) fn clear_agent(tx: &Transaction<'_>, agent: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM runtime_metadata WHERE key GLOB ?1",
        [format!("{}*", prefix(agent))],
    )?;
    Ok(())
}

pub(super) fn write_copy(
    tx: &Transaction<'_>,
    record: &ProviderQueueParking,
    source: Option<(&ProviderRecoveryEpisode, &TransientParking)>,
) -> Result<()> {
    clear_copy(tx, &record.agent_id, &record.message_id)?;
    let Some((episode, source)) = source else {
        return Ok(());
    };
    if record.reason != "chain_cooling"
        || record.not_before != source.copy.deadline
        || episode.key() != record.episode_key
        || episode.request_count != 0
        || episode.side_effect_boundary
        || episode.kind != ProviderRecoveryBudgetKind::Network
    {
        return Ok(());
    }
    let value = serde_json::json!({
        "parking": record,
        "revision": episode.parking_revision(),
        "source": source,
    });
    tx.execute(
        "INSERT INTO runtime_metadata (key, value, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
        params![
            key(&record.agent_id, &record.message_id),
            value.to_string(),
            timestamp(Utc::now())
        ],
    )?;
    Ok(())
}

impl RuntimeDb {
    pub(crate) fn recheck_transient_parking<'a>(
        &self,
        agent: &str,
        chain: &str,
        candidates: impl Iterator<Item = &'a [ProviderAdmissionScope]> + Clone,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.transaction(|tx| {
            let mut query = tx.prepare(
                "SELECT p.message_id, p.episode_key, p.not_before, e.revision, e.state, e.not_before,
                        e.binding_json
                 FROM provider_queue_parking p
                 JOIN queue_entries q ON q.message_id = p.message_id AND q.agent_id = p.agent_id
                 JOIN provider_recovery_episodes e ON e.episode_key = p.episode_key
                 WHERE p.agent_id = ?1 AND p.chain_fingerprint = ?2 AND p.reason = 'chain_cooling'
                   AND q.status IN ('queued','interrupted') AND e.state IN ('ready','cooling')
                   AND e.budget_kind = 'network' AND e.request_count = 0 AND e.side_effect_boundary = 0"
            )?;
            let rows = query.query_map(params![agent, chain], |row| Ok((
                row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?, row.get::<_, String>(4)?, row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
            )))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for (message, episode, raw, revision, state, floor, binding) in rows {
                let value: Option<String> = tx.query_row(
                    "SELECT value FROM runtime_metadata WHERE key = ?1", [key(agent, &message)],
                    |row| row.get(0),
                ).optional()?;
                let Some(evidence) = value.and_then(|v| serde_json::from_str::<Evidence>(&v).ok()) else {continue};
                let old = evidence.source.copy.deadline;
                if old <= now || old.to_rfc3339() != raw || evidence.revision != revision
                    || read_parking(tx, agent, &message)?.as_ref() != Some(&evidence.parking)
                    || !ProviderRecoveryBinding::matches_parking(&binding, &evidence.parking)
                    || (state == "cooling" && floor != Some(timestamp(old)))
                    || (state == "ready" && floor.is_some()) {
                    continue;
                }
                for scopes in candidates.clone() {
                    if fingerprint(scopes)? != evidence.source.candidate {continue;}
                    let mut matched = false;
                    for scope in scopes {
                        matched |= evidence.source.copy.matches(tx, scope)?;
                    }
                    if !matched {continue;}
                    let effective = blocked_with_backoffs(tx, scopes, now, false, Some(&self.provider_backoffs))?
                        .map_or(now, |block| block.not_before);
                    if effective >= old {break;}
                    if state == "cooling" {
                        ensure!(tx.execute(
                            "UPDATE provider_recovery_episodes SET not_before = ?1, revision = revision + 1
                             WHERE episode_key = ?2 AND revision = ?3 AND not_before = ?4",
                            params![timestamp(effective), episode, revision, timestamp(old)],
                        )? == 1, "provider episode changed during startup");
                    }
                    ensure!(tx.execute(
                        "UPDATE provider_queue_parking SET not_before = ?1
                         WHERE agent_id = ?2 AND message_id = ?3 AND episode_key = ?4 AND not_before = ?5",
                        params![effective.to_rfc3339(), agent, message, episode, raw],
                    )? == 1, "provider parking changed during startup");
                    clear_copy(tx, agent, &message)?;
                    break;
                }
            }
            Ok(())
        })
    }
}
