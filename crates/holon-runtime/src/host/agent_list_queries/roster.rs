use super::*;
use chrono::DateTime;
use holon_domain::{
    AgentLifecycleAttachment as Attachment, AgentPostureProjection, AgentRosterMembership,
    AgentSchedulingPosture as Posture, AgentSupervisionState, OperatorAttentionKind as Attention,
    OperatorAttentionProjection, WaitConditionKind, WaitConditionRecord, WorkItemRecord,
};
use holon_storage::agent_registry::relations::AgentRelations;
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

pub(crate) fn resolve_attachment(
    attachment: Option<&str>,
    identity: &AgentIdentityRecord,
) -> Result<Attachment> {
    match attachment {
        Some("independent") => Ok(Attachment::Independent),
        Some("supervision_attached") => Ok(Attachment::SupervisionAttached),
        // Legacy fixtures and installations may lack canonical relation rows.
        None if identity.ownership() == AgentOwnership::SelfOwned => Ok(Attachment::Independent),
        None => Ok(Attachment::SupervisionAttached),
        Some(_) => anyhow::bail!("invalid roster lifecycle attachment"),
    }
}

/// Resolves a legacy supervised child's direct supervisor when canonical
/// `agent_supervisions` has no row at all. SelfOwned identities are never
/// demoted, canonical Closed rows are never resurrected, and incomplete legacy
/// evidence yields `None` without failing the roster.
pub(crate) fn resolve_legacy_supervisor_tx(
    tx: &Transaction<'_>,
    identity: &AgentIdentityRecord,
    attachment: Attachment,
    has_canonical_supervision: bool,
) -> Option<String> {
    if attachment != Attachment::SupervisionAttached
        || has_canonical_supervision
        || identity.ownership() == AgentOwnership::SelfOwned
    {
        return None;
    }
    let mut issues = Vec::new();
    let lineage = AgentRelations
        .legacy_lineage(identity, &mut issues)
        .ok()
        .flatten()?;
    let task_id = identity.delegated_from_task_id.as_deref()?;
    let task = AgentRelations
        .legacy_task_evidence(tx, task_id)
        .ok()
        .flatten()?;
    let supervision = AgentRelations
        .legacy_supervision(identity, Some(&lineage), Some(&task), &mut issues)
        .ok()
        .flatten()?;
    (supervision.state != AgentSupervisionState::Closed).then_some(supervision.supervisor_agent_id)
}

pub(crate) fn derive_operator_attention<'a>(
    identity: &AgentIdentityRecord,
    state: &AgentState,
    posture: &AgentPostureProjection,
    deletion_since: Option<DateTime<Utc>>,
    cleanup_since: Option<DateTime<Utc>>,
    open_work_items: impl IntoIterator<Item = &'a WorkItemRecord>,
    active_wait_conditions: impl IntoIterator<Item = &'a WaitConditionRecord>,
) -> Option<OperatorAttentionProjection> {
    let projection = |kind, reason: &str, since| OperatorAttentionProjection {
        kind,
        reason: reason.into(),
        since,
    };
    if let Some(since) = deletion_since {
        return Some(projection(
            Attention::DeletionNeedsAttention,
            "agent deletion needs attention",
            since,
        ));
    }
    if let Some(since) = cleanup_since {
        return Some(projection(
            Attention::CleanupRequired,
            "subagent cleanup requires intervention",
            since,
        ));
    }
    if let Some(pause) = &state.projection_recovery_pause {
        return Some(projection(
            Attention::Blocked,
            &pause.reason,
            pause.paused_at,
        ));
    }
    if let Some(block) = &state.projection_dispatch_block {
        return Some(projection(
            Attention::Blocked,
            &format!("{}; {}", block.reason, block.release_condition),
            block.first_observed_at,
        ));
    }
    let kind = match posture.posture {
        Posture::WaitingForOperator => Attention::WaitingForOperator,
        Posture::Blocked => Attention::Blocked,
        _ => return None,
    };
    let wait = active_wait_conditions.into_iter().find(|wait| {
        wait.work_item_id == posture.work_item_id
            && (kind != Attention::WaitingForOperator || wait.kind == WaitConditionKind::Operator)
    });
    let since = wait
        .map(|wait| wait.created_at)
        .or_else(|| {
            posture.work_item_id.as_deref().and_then(|work_id| {
                open_work_items
                    .into_iter()
                    .find(|item| item.id == work_id)
                    // Legacy rows lack the transition time. Use a stable lower
                    // bound rather than reordering attention on every edit.
                    .map(|item| item.parked_at.unwrap_or(item.created_at))
            })
        })
        .unwrap_or(identity.created_at);
    Some(projection(kind, &posture.reason, since))
}

pub(crate) fn overlay_live_attention(
    mut current: Option<OperatorAttentionProjection>,
    prompt: Option<&crate::host::roster_attention::LivePrompt>,
) -> Option<OperatorAttentionProjection> {
    if let Some(prompt) = prompt {
        if current.as_ref().is_none_or(|attention| {
            attention.kind == Attention::WaitingForOperator && prompt.since < attention.since
        }) {
            current = Some(OperatorAttentionProjection {
                kind: Attention::WaitingForOperator,
                reason: prompt.reason.into(),
                since: prompt.since,
            });
        }
    }
    current
}

pub(crate) fn is_roster_member_hot(
    identity_status: AgentRegistryStatus,
    attachment: Attachment,
    status: &AgentStatus,
    pending: usize,
    has_open_work_or_wait: bool,
    posture: Posture,
    has_operator_attention: bool,
) -> bool {
    if identity_status == AgentRegistryStatus::Deleting {
        return has_operator_attention;
    }
    attachment == Attachment::Independent
        || matches!(
            status,
            AgentStatus::Booting | AgentStatus::AwakeRunning | AgentStatus::AwaitingTask
        )
        || pending != 0
        || has_open_work_or_wait
        || !matches!(posture, Posture::Unknown | Posture::Stopped | Posture::Idle)
        || has_operator_attention
}

pub(crate) fn resolve_root_supervisors<'a>(
    nodes: &'a BTreeMap<String, (Attachment, Option<&'a str>)>,
) -> HashMap<&'a str, Option<&'a str>> {
    let mut roots = HashMap::new();
    for (id, (attachment, _)) in nodes {
        if *attachment == Attachment::SupervisionAttached {
            resolve_root_for(id, nodes, &mut roots);
        }
    }
    roots
}

fn resolve_root_for<'a>(
    child: &'a str,
    nodes: &'a BTreeMap<String, (Attachment, Option<&'a str>)>,
    roots: &mut HashMap<&'a str, Option<&'a str>>,
) {
    let mut visited = BTreeSet::new();
    let mut id = child;
    let root = loop {
        if let Some(root) = roots.get(id) {
            break *root;
        }
        let Some((attachment, supervisor)) = nodes.get(id) else {
            break None;
        };
        if *attachment == Attachment::Independent {
            break Some(id);
        }
        if !visited.insert(id) {
            break None; // Broken/cyclic ancestry must never be treated as an independent root.
        }
        let Some(supervisor) = *supervisor else {
            break None;
        };
        id = supervisor;
    };
    roots.extend(visited.into_iter().map(|id| (id, root)));
}

struct LightCandidate {
    row: AgentRosterCandidate,
    identity: AgentIdentityRecord,
    attachment: Attachment,
    direct_supervisor: Option<String>,
}

fn load_light_candidates(
    db: &RuntimeDb,
    tx: &Transaction<'_>,
    rows: Vec<AgentRosterCandidate>,
) -> Result<(
    BTreeMap<String, LightCandidate>,
    HashMap<String, Option<String>>,
)> {
    let mut by_id = BTreeMap::new();
    for row in rows {
        db.check_read_cancellation()?;
        let identity: AgentIdentityRecord = serde_json::from_str(&row.identity_json)
            .with_context(|| format!("unreadable roster identity payload for {}", row.agent_id))?;
        anyhow::ensure!(
            identity.agent_id == row.agent_id
                && (identity.status == AgentRegistryStatus::Active
                    || (identity.status == AgentRegistryStatus::Deleting
                        && row.deletion_since.is_some())),
            "roster identity scope differs for {}",
            row.agent_id
        );
        let attachment = resolve_attachment(row.attachment.as_deref(), &identity)?;
        let direct_supervisor = if attachment == Attachment::Independent {
            None
        } else {
            row.supervisor.clone().or_else(|| {
                resolve_legacy_supervisor_tx(
                    tx,
                    &identity,
                    attachment,
                    row.has_canonical_supervision,
                )
            })
        };
        by_id.insert(
            row.agent_id.clone(),
            LightCandidate {
                row,
                identity,
                attachment,
                direct_supervisor,
            },
        );
    }
    let graph: BTreeMap<String, (Attachment, Option<&str>)> = by_id
        .iter()
        .map(|(id, candidate)| {
            (
                id.clone(),
                (candidate.attachment, candidate.direct_supervisor.as_deref()),
            )
        })
        .collect();
    let roots: HashMap<String, Option<String>> = resolve_root_supervisors(&graph)
        .into_iter()
        .map(|(id, root)| (id.to_owned(), root.map(str::to_owned)))
        .collect();
    Ok((by_id, roots))
}

fn hydrate_candidates(
    db: &RuntimeDb,
    tx: &Transaction<'_>,
    candidates: Vec<LightCandidate>,
    roots: &HashMap<String, Option<String>>,
    live: &BTreeMap<String, crate::host::roster_attention::LivePrompt>,
) -> Result<BTreeMap<String, Member>> {
    let mut decoded = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        db.check_read_cancellation()?;
        let state = match candidate.row.state_json.as_deref() {
            Some(payload) => serde_json::from_str(payload).with_context(|| {
                format!(
                    "unreadable roster agent state payload for {}",
                    candidate.row.agent_id
                )
            })?,
            None => try_stopped_unloaded_agent(&candidate.row.agent_id)?,
        };
        anyhow::ensure!(
            state.id == candidate.row.agent_id,
            "roster state scope differs"
        );
        let posture = if candidate.identity.status == AgentRegistryStatus::Deleting {
            Some(AgentPostureProjection {
                posture: Posture::Stopped,
                reason: "agent deletion needs attention".into(),
                work_item_id: None,
                task_id: None,
                run_id: None,
            })
        } else {
            crate::storage::derive_agent_posture_from_state(&state, candidate.row.pending > 0)?
        };
        decoded.push((candidate, state, posture));
    }

    let work_agents = decoded
        .iter()
        .filter(|(candidate, _, posture)| {
            candidate.identity.status == AgentRegistryStatus::Active
                && posture.is_none()
                && candidate.row.has_open_work_or_wait
        })
        .map(|(candidate, ..)| candidate.row.agent_id.as_str())
        .collect::<Vec<_>>();
    let mut work =
        holon_storage::agent_registry::list::collect_roster_work_facts(tx, &work_agents)?;

    let mut members = BTreeMap::new();
    for (candidate, mut state, posture) in decoded {
        db.check_read_cancellation()?;
        let row = candidate.row;
        let identity = candidate.identity;
        let attachment = candidate.attachment;
        let is_deleting = identity.status == AgentRegistryStatus::Deleting;
        let facts = work.remove(&row.agent_id).unwrap_or_default();
        let state_updated_at = row.state_updated_at.as_deref().map(timestamp).transpose()?;
        let cleanup_since = row.cleanup_since.as_deref().map(timestamp).transpose()?;
        let deletion_since = row.deletion_since.as_deref().map(timestamp).transpose()?;
        let posture = match posture {
            Some(posture) => posture,
            None => crate::storage::derive_roster_work_posture(&state, facts.clone())?,
        };
        let mut operator_attention = derive_operator_attention(
            &identity,
            &state,
            &posture,
            deletion_since,
            cleanup_since,
            facts.open_work_items.iter(),
            facts.active_wait_conditions.iter(),
        );
        if !is_deleting {
            operator_attention =
                overlay_live_attention(operator_attention, live.get(&row.agent_id));
        }
        let hot = is_roster_member_hot(
            identity.status,
            attachment,
            &state.status,
            row.pending,
            !is_deleting && row.has_open_work_or_wait,
            posture.posture,
            operator_attention.is_some(),
        );
        state.pending = row.pending;
        let updated_at =
            state_updated_at.map_or(identity.updated_at, |at| at.max(identity.updated_at));
        let root_supervisor_agent_id = roots.get(&row.agent_id).cloned().flatten();
        members.insert(
            row.agent_id,
            Member {
                identity,
                state,
                posture,
                membership: AgentRosterMembership {
                    lifecycle_attachment: attachment,
                    direct_supervisor_agent_id: candidate.direct_supervisor,
                    root_supervisor_agent_id,
                    operator_attention,
                    folded_subagent_count: 0,
                },
                updated_at,
                hot,
            },
        );
    }
    Ok(members)
}

pub(super) fn collect_members(
    db: &RuntimeDb,
    tx: &Transaction<'_>,
    observer: &ObserverSync,
    attention_index: &crate::host::roster_attention::RosterAttention,
) -> Result<BTreeMap<String, Member>> {
    let (rows, live) = attention_index.capture(|| observer.collect_roster_candidates(tx));
    let (by_id, roots) = load_light_candidates(db, tx, rows?)?;
    let mut members = hydrate_candidates(db, tx, by_id.into_values().collect(), &roots, &live)?;
    let folded_counts: HashMap<String, usize> = members
        .values()
        .filter(|member| {
            member.identity.status == AgentRegistryStatus::Active
                && member.membership.lifecycle_attachment == Attachment::SupervisionAttached
                && !member.hot
        })
        .filter_map(|member| member.membership.root_supervisor_agent_id.clone())
        .fold(HashMap::new(), |mut counts, root| {
            *counts.entry(root).or_default() += 1;
            counts
        });
    for (root, count) in folded_counts {
        if let Some(member) = members.get_mut(&root) {
            member.membership.folded_subagent_count = count;
        }
    }
    Ok(members)
}

/// Scoped subagent collection: decodes `AgentState` and loads work facts only
/// for `SupervisionAttached` children under the requested supervisor rather
/// than hydrating the entire fleet.
pub(super) fn collect_subagents_for_supervisor(
    db: &RuntimeDb,
    tx: &Transaction<'_>,
    observer: &ObserverSync,
    attention_index: &crate::host::roster_attention::RosterAttention,
    supervisor: &str,
) -> Result<Option<Vec<Member>>> {
    let (rows, live) = attention_index.capture(|| observer.collect_roster_candidates(tx));
    let (by_id, roots) = load_light_candidates(db, tx, rows?)?;
    let Some(parent) = by_id.get(supervisor) else {
        return Ok(None);
    };
    let is_root = parent.attachment == Attachment::Independent;
    let scoped = by_id
        .into_values()
        .filter(|candidate| {
            candidate.attachment == Attachment::SupervisionAttached
                && if is_root {
                    roots
                        .get(&candidate.row.agent_id)
                        .and_then(|root| root.as_deref())
                        == Some(supervisor)
                } else {
                    candidate.direct_supervisor.as_deref() == Some(supervisor)
                }
        })
        .collect::<Vec<_>>();
    let members = hydrate_candidates(db, tx, scoped, &roots, &live)?;
    Ok(Some(members.into_values().collect()))
}
