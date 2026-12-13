use super::*;
use chrono::DateTime;
use holon_domain::{
    AgentLifecycleAttachment as Attachment, AgentPostureProjection, AgentRosterMembership,
    AgentSchedulingPosture as Posture, OperatorAttentionKind as Attention,
    OperatorAttentionProjection, WaitConditionKind,
};
use holon_storage::observer_sync::{AgentRosterCandidate, ObserverSync};
use rusqlite::Transaction;

pub(super) struct Member {
    pub identity: AgentIdentityRecord,
    pub state: AgentState,
    pub posture: AgentPostureProjection,
    pub membership: AgentRosterMembership,
    pub updated_at: DateTime<Utc>,
    pub hot: bool,
}

fn timestamp(value: &str) -> Result<DateTime<Utc>> {
    value.parse().context("invalid roster timestamp")
}

pub(super) fn collect_members(
    db: &RuntimeDb,
    tx: &Transaction<'_>,
    observer: &ObserverSync,
    attention_index: &crate::host::roster_attention::RosterAttention,
) -> Result<BTreeMap<String, Member>> {
    let (rows, live) = attention_index.capture(|| observer.collect_roster_candidates(tx));
    let rows = rows?;
    let mut members = BTreeMap::new();
    let mut candidates = Vec::with_capacity(rows.len());
    for row in rows {
        db.check_read_cancellation()?;
        let identity: AgentIdentityRecord = serde_json::from_str(&row.identity_json)
            .with_context(|| format!("unreadable roster identity for {}", row.agent_id))?;
        anyhow::ensure!(
            identity.agent_id == row.agent_id && identity.status == AgentRegistryStatus::Active,
            "roster identity scope differs for {}",
            row.agent_id
        );
        let state = match row.state_json.as_deref() {
            Some(payload) => serde_json::from_str(payload)
                .with_context(|| format!("unreadable roster state for {}", row.agent_id))?,
            None => try_stopped_unloaded_agent(&row.agent_id)?,
        };
        anyhow::ensure!(state.id == row.agent_id, "roster state scope differs");
        let posture = crate::storage::derive_agent_posture_from_state(&state, row.pending > 0)?;
        candidates.push((row, identity, state, posture));
    }

    let work_agents = candidates
        .iter()
        .filter(|(row, _, _, posture)| posture.is_none() && row.has_open_work_or_wait)
        .map(|(row, ..)| row.agent_id.as_str())
        .collect::<Vec<_>>();
    let mut work =
        holon_storage::agent_registry::list::collect_roster_work_facts(tx, &work_agents)?;
    for (row, identity, mut state, posture) in candidates {
        db.check_read_cancellation()?;
        let facts = work.remove(&row.agent_id).unwrap_or_default();
        let state_updated_at = row.state_updated_at.as_deref().map(timestamp).transpose()?;
        let attachment = match row.attachment.as_deref() {
            Some("independent") => Attachment::Independent,
            Some("supervision_attached") => Attachment::SupervisionAttached,
            // Legacy fixtures and installations may lack canonical relation rows.
            None if identity.ownership() == AgentOwnership::SelfOwned => Attachment::Independent,
            None => Attachment::SupervisionAttached,
            Some(_) => anyhow::bail!("invalid roster lifecycle attachment"),
        };
        let posture = match posture {
            Some(posture) => posture,
            None => crate::storage::derive_roster_work_posture(&state, facts.clone())?,
        };
        let mut operator_attention = attention(&row, &identity, &state, &posture, &facts)?;
        if let Some(prompt) = live.get(&row.agent_id) {
            if operator_attention.as_ref().is_none_or(|attention| {
                attention.kind == Attention::WaitingForOperator && prompt.since < attention.since
            }) {
                operator_attention = Some(OperatorAttentionProjection {
                    kind: Attention::WaitingForOperator,
                    reason: prompt.reason.into(),
                    since: prompt.since,
                });
            }
        }
        let hot = attachment == Attachment::Independent
            || matches!(
                state.status,
                AgentStatus::Booting | AgentStatus::AwakeRunning | AgentStatus::AwaitingTask
            )
            || row.pending != 0
            || row.has_open_work_or_wait
            || !matches!(
                posture.posture,
                Posture::Unknown | Posture::Stopped | Posture::Idle
            )
            || operator_attention.is_some();
        state.pending = row.pending;
        let updated_at =
            state_updated_at.map_or(identity.updated_at, |at| at.max(identity.updated_at));
        members.insert(
            row.agent_id,
            Member {
                identity,
                state,
                posture,
                membership: AgentRosterMembership {
                    lifecycle_attachment: attachment,
                    direct_supervisor_agent_id: row.supervisor,
                    operator_attention,
                    ..Default::default()
                },
                updated_at,
                hot,
            },
        );
    }
    let mut roots = HashMap::new();
    for (id, member) in &members {
        if member.membership.lifecycle_attachment == Attachment::SupervisionAttached {
            root_for(id, &members, &mut roots);
        }
    }
    let roots = roots
        .into_iter()
        .map(|(id, root)| (id.to_owned(), root.map(str::to_owned)))
        .collect::<Vec<_>>();
    for (id, root) in roots {
        let Some(root) = root else { continue };
        let member = members.get_mut(&id).context("missing roster child")?;
        member.membership.root_supervisor_agent_id = Some(root.clone());
        if !member.hot {
            members
                .get_mut(&root)
                .context("missing roster root")?
                .membership
                .folded_subagent_count += 1;
        }
    }
    Ok(members)
}

fn root_for<'a>(
    child: &'a str,
    members: &'a BTreeMap<String, Member>,
    roots: &mut HashMap<&'a str, Option<&'a str>>,
) {
    let mut visited = BTreeSet::new();
    let mut id = child;
    let root = loop {
        if let Some(root) = roots.get(id) {
            break *root;
        }
        let Some(member) = members.get(id) else {
            break None;
        };
        if member.membership.lifecycle_attachment == Attachment::Independent {
            break Some(id);
        }
        if !visited.insert(id) {
            break None; // Broken/cyclic ancestry must never be treated as an independent root.
        }
        let Some(supervisor) = member.membership.direct_supervisor_agent_id.as_deref() else {
            break None;
        };
        id = supervisor;
    };
    roots.extend(visited.into_iter().map(|id| (id, root)));
}

fn attention(
    row: &AgentRosterCandidate,
    identity: &AgentIdentityRecord,
    state: &AgentState,
    posture: &AgentPostureProjection,
    facts: &crate::runtime_db::agent_list::AgentPostureFacts,
) -> Result<Option<OperatorAttentionProjection>> {
    let projection = |kind, reason: &str, since| OperatorAttentionProjection {
        kind,
        reason: reason.into(),
        since,
    };
    if let Some(since) = row.deletion_since.as_deref() {
        return Ok(Some(projection(
            Attention::DeletionNeedsAttention,
            "agent deletion needs attention",
            timestamp(since)?,
        )));
    }
    if let Some(since) = row.cleanup_since.as_deref() {
        return Ok(Some(projection(
            Attention::CleanupRequired,
            "subagent cleanup requires intervention",
            timestamp(since)?,
        )));
    }
    if let Some(pause) = &state.projection_recovery_pause {
        return Ok(Some(projection(
            Attention::Blocked,
            &pause.reason,
            pause.paused_at,
        )));
    }
    let kind = match posture.posture {
        Posture::WaitingForOperator => Attention::WaitingForOperator,
        Posture::Blocked => Attention::Blocked,
        _ => return Ok(None),
    };
    let item = facts
        .open_work_items
        .iter()
        .find(|item| Some(item.id.as_str()) == posture.work_item_id.as_deref());
    let wait = facts.active_wait_conditions.iter().find(|wait| {
        wait.work_item_id == posture.work_item_id
            && (kind != Attention::WaitingForOperator || wait.kind == WaitConditionKind::Operator)
    });
    let since = wait
        .map(|wait| wait.created_at)
        .or_else(|| item.map(|item| item.updated_at))
        .unwrap_or(identity.created_at);
    Ok(Some(projection(kind, &posture.reason, since)))
}
