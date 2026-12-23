use super::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(crate) mod roster;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentFilter {
    #[default]
    Folded,
    Active,
    All,
}

pub struct SubagentListItemData {
    pub identity: AgentIdentityView,
    pub status: AgentStatus,
    pub scheduling_posture: holon_domain::AgentPostureProjection,
    pub latest_brief: Option<AgentRosterLatestBriefData>,
    pub updated_at: chrono::DateTime<Utc>,
    pub direct_supervisor_agent_id: Option<String>,
}

pub struct SubagentListPageData {
    pub subagents: Vec<SubagentListItemData>,
    pub next_key: Option<(chrono::DateTime<Utc>, String)>,
}

fn secondary_workspace_ids(state: &AgentState) -> impl Iterator<Item = &str> {
    let active_id = state
        .active_workspace_entry
        .as_ref()
        .map(|entry| entry.workspace_id.as_str());
    state
        .attached_workspaces
        .iter()
        .map(String::as_str)
        .filter(move |id| Some(*id) != active_id)
}

fn agent_list_entry_from_snapshot_facts<'a>(
    identity: AgentIdentityRecord,
    agent: AgentState,
    catalog: impl Into<crate::config::ModelListCatalog<'a>>,
    default_agent_id: &str,
    scheduling_posture: crate::types::AgentPostureProjection,
    attached_workspaces: Vec<crate::types::AgentListWorkspaceEntry>,
    acp_model: Option<holon_domain::AcpModelView>,
) -> Result<AgentListEntry> {
    let model = crate::runtime::try_agent_model_list_summary_for_catalog(catalog, &agent)?;
    let runtime_model = holon_domain::RuntimeModelView::for_driver(
        &agent.execution_driver,
        &holon_domain::SlimAgentModelDto::from(&model),
        acp_model.as_ref().or(agent.acp_model.as_deref()),
    );
    let waiting_reason = crate::runtime::lightweight_agent_list_waiting_reason(&agent);
    let identity_status = identity.status;
    Ok(AgentListEntry {
        roster: Default::default(),
        observation: None,
        identity: AgentIdentityView::from_owned_record(identity, default_agent_id),
        lifecycle: holon_domain::AgentLifecycleHint::from_identity_and_status(
            &agent.id,
            identity_status,
            agent.status.clone(),
        ),
        status: agent.status,
        scheduling_posture,
        pending: agent.pending,
        current_run_id: agent.current_run_id,
        waiting_reason,
        model,
        execution_driver: Some(agent.execution_driver),
        runtime_model: Some(runtime_model),
        active_workspace_entry: agent
            .active_workspace_entry
            .map(crate::types::ActiveWorkspaceEntry::without_projection_metadata),
        attached_workspaces,
    })
}

fn roster_latest_brief(
    row: Option<crate::runtime_db::AgentRosterLatestBriefRow>,
) -> Result<Option<AgentRosterLatestBriefData>> {
    row.map(|brief| {
        Ok(AgentRosterLatestBriefData {
            brief_id: brief.brief_id,
            created_event_seq: brief
                .created_event_seq
                .map(u64::try_from)
                .transpose()
                .context("negative latest Brief linkage")?,
            created_at: brief
                .created_at
                .parse()
                .context("unreadable latest brief timestamp")?,
            preview: brief_preview(brief.preview),
        })
    })
    .transpose()
}

impl RuntimeHost {
    pub async fn list_agents(&self) -> Result<Vec<crate::runtime::OwnedAgentSummaryRead>> {
        let mut summaries = Vec::new();
        let identities = self
            .inner
            .registry
            .agent_identity_reads(|record| record.status == AgentRegistryStatus::Active)?;
        let axes = self
            .runtime_db()
            .agent_canonical_relations()
            .active_attachment_and_durability_map()?;
        for identity in identities {
            let (attachment, durability) = axes
                .get(&identity.agent_id)
                .copied()
                .unwrap_or((None, None));
            if !is_persistent_independent_from_axes(&identity, attachment, durability) {
                continue;
            }
            let summary = self
                .local_agent_summary(&identity.agent_id)
                .await
                .map_err(|error| match error {
                    PublicAgentError::Runtime(error) => error,
                    error => error.into(),
                })?;
            summaries.push(summary);
        }
        // Identity selection is already sorted by the canonical Agent ID.
        Ok(summaries)
    }

    /// Run inside a registered blocking worker; no hidden async SQL task.
    #[cfg(test)]
    pub(crate) fn list_agent_entries_for_parent_scoped(
        &self,
        parent_agent_id: Option<&str>,
        db: &RuntimeDb,
    ) -> Result<OwnedAgentListRead> {
        db.check_read_scope()?;
        let identities = self.agent_list_identities(parent_agent_id)?;
        let agent_ids = identities
            .iter()
            .map(|record| record.agent_id.clone())
            .collect::<Vec<_>>();
        let rows = db.agent_list_posture_rows(&agent_ids)?;
        let entries = self.agent_list_entries_from_rows(identities, rows, db)?;
        OwnedAgentListRead::from_observer_entries(entries)
    }

    #[cfg(test)]
    fn agent_list_identities(
        &self,
        parent_agent_id: Option<&str>,
    ) -> Result<Vec<AgentIdentityRecord>> {
        let axes = self
            .runtime_db()
            .agent_canonical_relations()
            .active_attachment_and_durability_map()?;
        let mut selected = Vec::new();
        for record in self.agent_identity_records()? {
            let (attachment, durability) =
                axes.get(&record.agent_id).copied().unwrap_or((None, None));
            if record.status == AgentRegistryStatus::Active
                && is_persistent_independent_from_axes(&record, attachment, durability)
                && parent_agent_id.map_or(true, |parent| {
                    record
                        .lineage_parent_agent_id
                        .as_deref()
                        .or(record.parent_agent_id.as_deref())
                        == Some(parent)
                })
            {
                selected.push(record);
            }
        }
        Ok(selected)
    }

    #[cfg(test)]
    fn agent_list_entries_from_rows(
        &self,
        identities: Vec<AgentIdentityRecord>,
        rows: crate::runtime_db::agent_list::AgentListPostureRows,
        db: &RuntimeDb,
    ) -> Result<Vec<AgentListEntry>> {
        let mut rows_by_agent = rows
            .rows
            .into_iter()
            .map(|row| (row.agent_id.clone(), row))
            .collect::<HashMap<_, _>>();
        let catalog = RuntimeModelCatalog::from_config(&self.config());
        let mut entries = Vec::new();
        for identity in identities {
            db.check_read_cancellation()?;
            let row = rows_by_agent.remove(&identity.agent_id);
            entries.push(self.agent_list_entry_from_projection_row(&identity, row, &catalog));
        }
        entries.sort_by(|left, right| left.identity.agent_id.cmp(&right.identity.agent_id));
        db.check_read_scope()?;
        Ok(entries)
    }

    /// Maps one roster member's committed batch rows to its list entry.
    /// Resident runtimes are intentionally served from the same committed
    /// view as unloaded members: `/agents/list` never starts a runtime and
    /// never mixes per-agent read views. Unreadable payloads degrade this
    /// one member to placeholder facts, matching the previous per-agent
    /// read-error behavior.
    #[cfg(test)]
    fn agent_list_entry_from_projection_row(
        &self,
        identity: &AgentIdentityRecord,
        row: Option<AgentListPostureRow>,
        catalog: &RuntimeModelCatalog,
    ) -> AgentListEntry {
        let agent = match row.as_ref().and_then(|row| row.agent_state_json.as_deref()) {
            Some(payload) => match serde_json::from_str::<AgentState>(payload) {
                Ok(agent) => agent,
                Err(error) => {
                    warn!(
                        agent_id = %identity.agent_id,
                        error = %error,
                        "failed to read agent state for /agents/list; using stopped placeholder"
                    );
                    stopped_unloaded_agent(&identity.agent_id)
                }
            },
            None => stopped_unloaded_agent(&identity.agent_id),
        };
        let model = crate::runtime::agent_model_state_for_catalog(
            catalog,
            &self.runtime_context_config(),
            &agent,
        );
        let scheduling_posture = match row {
            Some(row) => match row.facts {
                Ok(mut facts) => {
                    facts.current_work_item_id = agent.current_work_item_id.clone();
                    facts.has_queued_input = row.has_queued_input;
                    crate::storage::read_models::agent_posture_from_facts(&agent, &facts)
                }
                Err(error) => {
                    warn!(
                        agent_id = %identity.agent_id,
                        error = %error,
                        "failed to read agent posture for /agents/list; using unknown placeholder"
                    );
                    crate::types::AgentPostureProjection::default()
                }
            },
            None => crate::types::AgentPostureProjection::default(),
        };
        let waiting_reason = crate::runtime::lightweight_agent_list_waiting_reason(&agent);
        let attached_workspaces = self
            .inner
            .runtime_db
            .agent_secondary_workspace_list_entries(&agent);
        let list_model: crate::types::AgentListModelSummary = (&model).into();
        let acp_model = if !agent.execution_driver.is_native() {
            let cache_key = self.acp_model_cache_key_for_state(&identity.agent_id, &agent);
            let request = self
                .runtime_db()
                .acp_model_request_scoped(&identity.agent_id, identity.incarnation)
                .unwrap_or_default();
            let cached_choices = cache_key
                .as_ref()
                .and_then(|key| self.acp_model_cache().get(key));
            let last_confirmed = crate::runtime::acp_model::LastConfirmedAcpState::from_session(
                agent.acp_session_state.as_deref(),
            );
            Some(crate::runtime::acp_model::build_model_view(
                &agent.execution_driver,
                last_confirmed,
                &self.config().stored_config.runtime.acp,
                request,
                None,
                cached_choices,
            ))
        } else {
            None
        };
        let runtime_model = holon_domain::RuntimeModelView::for_driver(
            &agent.execution_driver,
            &holon_domain::SlimAgentModelDto::from(&list_model),
            acp_model.as_ref(),
        );
        AgentListEntry {
            roster: Default::default(),
            observation: None,
            identity: AgentIdentityView::from_record(identity, &self.config().default_agent_id),
            lifecycle: AgentLifecycleHint::from_identity_and_status(
                &agent.id,
                identity.status,
                agent.status.clone(),
            ),
            status: agent.status,
            scheduling_posture,
            pending: agent.pending,
            current_run_id: agent.current_run_id,
            waiting_reason,
            model: list_model,
            execution_driver: Some(agent.execution_driver),
            runtime_model: Some(runtime_model),
            active_workspace_entry: agent
                .active_workspace_entry
                .map(crate::types::ActiveWorkspaceEntry::without_projection_metadata),
            attached_workspaces,
        }
    }

    pub async fn operator_agent_tree(&self) -> Result<OwnedAgentTreeRead> {
        self.read_agent_tree().await
    }

    pub(super) fn agent_list_entry_from_storage(
        &self,
        identity: &AgentIdentityRecord,
    ) -> Result<AgentListEntry> {
        let storage = self.agent_storage(&identity.agent_id)?;
        let agent = match storage.read_agent() {
            Ok(Some(agent)) => agent,
            Ok(None) => try_stopped_unloaded_agent(&identity.agent_id)?,
            Err(error) => {
                warn!(
                    agent_id = %identity.agent_id,
                    error = %error,
                    "failed to read agent state for /agents/list; using stopped placeholder"
                );
                try_stopped_unloaded_agent(&identity.agent_id)?
            }
        };
        let model = crate::runtime::try_agent_model_list_summary_for_catalog(
            self.inner.registry.model_catalog().as_ref(),
            &agent,
        )?;
        let read_models = crate::storage::RuntimeReadModels::borrowed_for_agent(
            self.runtime_db(),
            &identity.agent_id,
        )?;
        let scheduling_posture = match read_models.agent_posture_for_snapshot(&agent) {
            Ok(posture) => posture,
            Err(error) => {
                warn!(
                    agent_id = %identity.agent_id,
                    error = %error,
                    "failed to read agent posture for /agents/list; using unknown placeholder"
                );
                crate::types::AgentPostureProjection::default()
            }
        };
        let waiting_reason = crate::runtime::lightweight_agent_list_waiting_reason(&agent);
        let attached_workspaces = self
            .inner
            .runtime_db
            .agent_secondary_workspace_list_entries(&agent);
        let acp_model = if !agent.execution_driver.is_native() {
            let cache_key = self.acp_model_cache_key_for_state(&identity.agent_id, &agent);
            let request = self
                .runtime_db()
                .acp_model_request_scoped(&identity.agent_id, identity.incarnation)?;
            let cached_choices = cache_key
                .as_ref()
                .and_then(|key| self.acp_model_cache().get(key));
            let last_confirmed = crate::runtime::acp_model::LastConfirmedAcpState::from_session(
                agent.acp_session_state.as_deref(),
            );
            Some(crate::runtime::acp_model::build_model_view(
                &agent.execution_driver,
                last_confirmed,
                &self.config().stored_config.runtime.acp,
                request,
                None,
                cached_choices,
            ))
        } else {
            None
        };
        let runtime_model = holon_domain::RuntimeModelView::for_driver(
            &agent.execution_driver,
            &holon_domain::SlimAgentModelDto::from(&model),
            acp_model.as_ref(),
        );
        Ok(AgentListEntry {
            roster: Default::default(),
            observation: None,
            identity: AgentIdentityView::from_record(identity, &self.config().default_agent_id),
            lifecycle: holon_domain::AgentLifecycleHint::from_identity_and_status(
                &agent.id,
                identity.status,
                agent.status.clone(),
            ),
            status: agent.status,
            scheduling_posture,
            pending: agent.pending,
            current_run_id: agent.current_run_id,
            waiting_reason,
            model,
            execution_driver: Some(agent.execution_driver),
            runtime_model: Some(runtime_model),
            active_workspace_entry: agent
                .active_workspace_entry
                .map(crate::types::ActiveWorkspaceEntry::without_projection_metadata),
            attached_workspaces,
        })
    }

    /// Authoritative roster snapshot data (S4): membership, per-Agent
    /// committed event windows, and latest canonical Brief anchors from one
    /// committed database read view. All-or-nothing: any per-Agent assembly
    /// failure fails the whole snapshot, and entries reflect committed
    /// canonical state instead of in-memory runtime watchers.
    #[cfg(any(test, feature = "http-test-support"))]
    pub fn agent_roster_snapshot(&self) -> Result<AgentRosterSnapshotData> {
        self.agent_roster_snapshot_in_scoped(self.runtime_db())
    }

    pub fn agent_roster_snapshot_scoped(&self, db: &RuntimeDb) -> Result<AgentRosterSnapshotData> {
        db.check_read_scope()?;
        self.agent_roster_snapshot_in_scoped(db)
    }

    fn agent_roster_snapshot_in_scoped(&self, db: &RuntimeDb) -> Result<AgentRosterSnapshotData> {
        let config = self.config();
        let catalog = crate::config::ModelListCatalog::from_config(&config);
        db.read_committed_roster(|tx, observer| {
            let members = roster::collect_members(db, tx, observer, &self.inner.roster_attention)?;
            let (runtime_id, event_log_epoch, visibility_policy_generation) =
                observer.roster_snapshot_metadata(tx)?;
            let members = members
                .into_values()
                .filter(|member| member.hot)
                .collect::<Vec<_>>();
            let mut anchors = observer.collect_selected_roster_anchors(
                tx,
                &members
                    .iter()
                    .map(|member| member.identity.agent_id.as_str())
                    .collect::<Vec<_>>(),
            )?;
            let workspace_ids = members
                .iter()
                .flat_map(|member| secondary_workspace_ids(&member.state))
                .collect();
            let workspaces =
                holon_storage::workspace_context::workspace_entries_for_ids(tx, &workspace_ids)?;
            let mut agents = Vec::with_capacity(members.len());
            for member in members {
                db.check_read_cancellation()?;
                let anchor = anchors
                    .remove(&member.identity.agent_id)
                    .context("missing roster anchors")?;
                let latest_brief = roster_latest_brief(anchor.latest_brief)?;
                let mut seen = BTreeSet::new();
                let attached_workspaces = secondary_workspace_ids(&member.state)
                    .filter(|id| seen.insert(*id))
                    .filter_map(|id| workspaces.get(id).cloned().map(Into::into))
                    .collect();
                let acp_model = if !member.state.execution_driver.is_native() {
                    let request = crate::runtime::acp_model::read_request(
                        tx,
                        &member.identity.agent_id,
                        member.identity.incarnation,
                    )?;
                    let cache_key = self
                        .acp_model_cache_key_for_state(&member.identity.agent_id, &member.state);
                    let cached_choices = cache_key
                        .as_ref()
                        .and_then(|key| self.acp_model_cache().get(key));
                    let last_confirmed =
                        crate::runtime::acp_model::LastConfirmedAcpState::from_session(
                            member.state.acp_session_state.as_deref(),
                        );
                    let loaded_runtime = self.inner.runtimes.try_read().ok().and_then(|registry| {
                        registry
                            .agents
                            .get(&member.identity.agent_id)
                            .filter(|entry| entry.accepts_host_access())
                            .map(|entry| entry.runtime.clone())
                    });
                    Some(if let Some(runtime) = loaded_runtime {
                        runtime.live_acp_model_view(
                            &member.state.execution_driver,
                            last_confirmed,
                            request,
                            cached_choices,
                        )
                    } else {
                        crate::runtime::acp_model::build_model_view(
                            &member.state.execution_driver,
                            last_confirmed,
                            &config.stored_config.runtime.acp,
                            request,
                            None,
                            cached_choices,
                        )
                    })
                } else {
                    None
                };
                let mut agent = agent_list_entry_from_snapshot_facts(
                    member.identity,
                    member.state,
                    catalog,
                    &config.default_agent_id,
                    member.posture,
                    attached_workspaces,
                    acp_model,
                )?;
                agent.roster = member.membership;
                agents.push(AgentRosterEntryData {
                    agent,
                    event_head_seq: anchor.event_head_seq,
                    oldest_retained_seq: anchor.oldest_retained_seq,
                    latest_brief,
                });
            }
            db.check_read_scope()?;
            Ok(AgentRosterSnapshotData {
                runtime_id,
                event_log_epoch,
                visibility_policy_generation,
                agents,
            })
        })
    }

    pub fn subagent_list_page_scoped(
        &self,
        db: &RuntimeDb,
        supervisor: &str,
        filter: SubagentFilter,
        limit: usize,
        after: Option<(chrono::DateTime<Utc>, String)>,
    ) -> Result<Option<SubagentListPageData>> {
        anyhow::ensure!((1..=100).contains(&limit), "invalid subagent page limit");
        db.check_read_scope()?;
        let config = self.config();
        db.read_committed_roster(|tx, observer| {
            let Some(children) = roster::collect_subagents_for_supervisor(
                db,
                tx,
                observer,
                &self.inner.roster_attention,
                supervisor,
            )?
            else {
                return Ok(None);
            };
            let key = |member: &roster::Member| std::cmp::Reverse(member.updated_at);
            let mut selected = children
                .into_iter()
                .filter(|member| match filter {
                    SubagentFilter::Folded => {
                        member.identity.status == AgentRegistryStatus::Active && !member.hot
                    }
                    SubagentFilter::Active => member.hot,
                    SubagentFilter::All => true,
                })
                .filter(|member| {
                    after.as_ref().is_none_or(|(at, id)| {
                        (key(member), &member.identity.agent_id) > (std::cmp::Reverse(*at), id)
                    })
                })
                .collect::<Vec<_>>();
            selected.sort_unstable_by(|a, b| {
                (key(a), &a.identity.agent_id).cmp(&(key(b), &b.identity.agent_id))
            });
            let has_more = selected.len() > limit;
            selected.truncate(limit);
            let next_key = selected
                .last()
                .filter(|_| has_more)
                .map(|member| (member.updated_at, member.identity.agent_id.clone()));
            let mut anchors = observer.collect_selected_roster_anchors(
                tx,
                &selected
                    .iter()
                    .map(|member| member.identity.agent_id.as_str())
                    .collect::<Vec<_>>(),
            )?;
            let mut subagents = Vec::with_capacity(selected.len());
            for member in selected {
                db.check_read_cancellation()?;
                let anchor = anchors
                    .remove(&member.identity.agent_id)
                    .context("missing subagent anchors")?;
                subagents.push(SubagentListItemData {
                    identity: AgentIdentityView::from_owned_record(
                        member.identity,
                        &config.default_agent_id,
                    ),
                    status: member.state.status,
                    scheduling_posture: member.posture,
                    latest_brief: roster_latest_brief(anchor.latest_brief)?,
                    updated_at: member.updated_at,
                    direct_supervisor_agent_id: member.membership.direct_supervisor_agent_id,
                });
            }
            db.check_read_scope()?;
            Ok(Some(SubagentListPageData {
                subagents,
                next_key,
            }))
        })
    }

    /// Per-Agent canonical projection snapshot data (S5) assembled from one
    /// committed read view. Returns `None` when the Agent is not active, so
    /// unknown and deleted identities stay indistinguishable. Authenticated
    /// observers may snapshot active subagents (#5180); roster listing
    /// membership stays a separate contract. Assembly is all-or-nothing: an
    /// unreadable anchor fails the whole request instead of substituting
    /// placeholder facts.
    #[cfg(any(test, feature = "http-test-support"))]
    pub fn agent_projection_snapshot(
        &self,
        agent_id: &str,
    ) -> Result<Option<AgentProjectionSnapshotData>> {
        self.agent_projection_snapshot_in_scoped(agent_id, self.runtime_db())
    }

    pub fn agent_projection_snapshot_scoped(
        &self,
        agent_id: &str,
        db: &RuntimeDb,
    ) -> Result<Option<AgentProjectionSnapshotData>> {
        db.check_read_scope()?;
        self.agent_projection_snapshot_in_scoped(agent_id, db)
    }

    fn agent_projection_snapshot_in_scoped(
        &self,
        agent_id: &str,
        db: &RuntimeDb,
    ) -> Result<Option<AgentProjectionSnapshotData>> {
        let rows = db.agent_projection_snapshot_rows(agent_id)?;
        db.check_read_scope()?;
        let row = match rows.row {
            Some(row) => row,
            None => return Ok(None),
        };
        let identity: AgentIdentityRecord =
            serde_json::from_str(&row.identity_json).map_err(|error| {
                anyhow!(
                    "unreadable projection identity payload for {}: {error}",
                    row.agent_id
                )
            })?;
        let mut agent_state = row
            .agent_state_json
            .as_deref()
            .map(|payload| {
                serde_json::from_str::<AgentState>(payload).map_err(|error| {
                    anyhow!(
                        "unreadable projection agent state payload for {}: {error}",
                        row.agent_id
                    )
                })
            })
            .transpose()?;
        if let Some(state) = &mut agent_state {
            state.pending = row.pending_input_count;
        }
        let config = self.config();
        let catalog = crate::config::ModelListCatalog::from_config(&config);
        let mut agent =
            self.agent_list_entry_from_committed_state_in(identity, agent_state, catalog, db)?;
        if let Some(attachment) = row.canonical_relations.lifecycle_attachment.as_ref() {
            agent.roster.lifecycle_attachment = attachment.attachment;
        }
        if agent.roster.lifecycle_attachment
            == holon_domain::AgentLifecycleAttachment::SupervisionAttached
        {
            agent.roster.direct_supervisor_agent_id = row
                .canonical_relations
                .supervision
                .as_ref()
                .filter(|supervision| {
                    matches!(
                        supervision.state,
                        AgentSupervisionState::Active | AgentSupervisionState::CleanupRequired
                    )
                })
                .map(|supervision| supervision.supervisor_agent_id.clone());
        }
        let current_work_item = row
            .current_work_item
            .map(|work_item| -> Result<AgentWorkItemAnchorData> {
                Ok(AgentWorkItemAnchorData {
                    work_item_id: work_item.work_item_id,
                    state: crate::runtime_db::observer_sync::parse_work_item_state(
                        &work_item.state,
                    )?,
                    // A stored NULL is the pre-plan state; the wire anchor
                    // is non-optional and maps it to the draft baseline.
                    plan_status: work_item
                        .plan_status
                        .as_deref()
                        .map(crate::runtime_db::observer_sync::parse_work_item_plan_status)
                        .transpose()?
                        .unwrap_or(crate::types::WorkItemPlanStatus::Draft),
                    revision: u64::try_from(work_item.revision)
                        .map_err(|_| anyhow!("negative work item revision for {}", row.agent_id))?,
                    updated_at: chrono::DateTime::parse_from_rfc3339(&work_item.updated_at)
                        .map(|parsed| parsed.with_timezone(&Utc))
                        .map_err(|error| {
                            anyhow!(
                                "unreadable work item timestamp for {}: {error}",
                                row.agent_id
                            )
                        })?,
                })
            })
            .transpose()?;
        let latest_brief = row
            .latest_brief
            .map(|brief| -> Result<AgentRosterLatestBriefData> {
                Ok(AgentRosterLatestBriefData {
                    brief_id: brief.brief_id,
                    created_event_seq: brief
                        .created_event_seq
                        .map(|seq| {
                            u64::try_from(seq).map_err(|_| {
                                anyhow!("negative latest brief linkage for {}", row.agent_id)
                            })
                        })
                        .transpose()?,
                    created_at: chrono::DateTime::parse_from_rfc3339(&brief.created_at)
                        .map(|parsed| parsed.with_timezone(&Utc))
                        .map_err(|error| {
                            anyhow!(
                                "unreadable latest brief timestamp for {}: {error}",
                                row.agent_id
                            )
                        })?,
                    preview: brief_preview(brief.preview),
                })
            })
            .transpose()?;
        // Hydration references mirror the anchors the projection itself
        // names; each id resolves through the per-family batch record API.
        let hydration_references = projection_hydration_references(
            row.latest_message_id.as_deref(),
            row.latest_transcript_entry_id.as_deref(),
            latest_brief.as_ref().map(|brief| brief.brief_id.as_str()),
        )?;
        db.check_read_scope()?;
        Ok(Some(AgentProjectionSnapshotData {
            runtime_id: rows.runtime_id,
            event_log_epoch: rows.event_log_epoch,
            visibility_policy_generation: rows.visibility_policy_generation,
            agent_id: row.agent_id,
            snapshot_through_seq: row.event_head_seq,
            event_head_seq: row.event_head_seq,
            oldest_retained_seq: row.oldest_retained_seq,
            agent,
            canonical_relations: row.canonical_relations,
            current_work_item,
            conversation: ConversationRevisionAnchorsData {
                latest_message_id: row.latest_message_id,
                latest_transcript_entry_id: row.latest_transcript_entry_id,
            },
            latest_brief,
            hydration_references,
        }))
    }

    /// Builds one roster `AgentListEntry` from the committed identity and
    /// AgentState captured by the snapshot read view. Unlike
    /// `agent_list_entry_from_storage`, read failures propagate: the roster
    /// is all-or-nothing and never substitutes placeholder facts. A member
    /// with no committed state yet keeps the stopped placeholder semantics
    /// it would also get from `/agents/list`.
    #[cfg(test)]
    fn agent_list_entry_from_committed_state<'a>(
        &self,
        identity: AgentIdentityRecord,
        agent_state: Option<AgentState>,
        catalog: impl Into<crate::config::ModelListCatalog<'a>>,
    ) -> Result<AgentListEntry> {
        self.agent_list_entry_from_committed_state_in(
            identity,
            agent_state,
            catalog,
            self.runtime_db(),
        )
    }

    fn agent_list_entry_from_committed_state_in<'a>(
        &self,
        identity: AgentIdentityRecord,
        agent_state: Option<AgentState>,
        catalog: impl Into<crate::config::ModelListCatalog<'a>>,
        db: &RuntimeDb,
    ) -> Result<AgentListEntry> {
        let read_models =
            crate::storage::RuntimeReadModels::borrowed_for_agent(db, &identity.agent_id)?;
        let agent = match agent_state {
            Some(agent) => agent,
            None => try_stopped_unloaded_agent(&identity.agent_id)?,
        };
        let scheduling_posture = read_models.agent_posture_for_snapshot(&agent)?;
        let attached_workspaces = db.agent_secondary_workspace_list_entries(&agent);
        let acp_model = if !agent.execution_driver.is_native() {
            let cache_key = self.acp_model_cache_key_for_state(&identity.agent_id, &agent);
            let request = db.acp_model_request_scoped(&identity.agent_id, identity.incarnation)?;
            let cached_choices = cache_key
                .as_ref()
                .and_then(|key| self.acp_model_cache().get(key));
            let last_confirmed = crate::runtime::acp_model::LastConfirmedAcpState::from_session(
                agent.acp_session_state.as_deref(),
            );
            Some(crate::runtime::acp_model::build_model_view(
                &agent.execution_driver,
                last_confirmed,
                &self.config().stored_config.runtime.acp,
                request,
                None,
                cached_choices,
            ))
        } else {
            None
        };
        agent_list_entry_from_snapshot_facts(
            identity,
            agent,
            catalog,
            &self.config().default_agent_id,
            scheduling_posture,
            attached_workspaces,
            acp_model,
        )
    }

    pub async fn public_agent_activity_snapshots(
        &self,
    ) -> Result<Vec<PublicAgentActivitySnapshot>> {
        let mut snapshots = Vec::new();
        let axes = self
            .runtime_db()
            .agent_canonical_relations()
            .active_attachment_and_durability_map()?;
        for identity in self
            .agent_identity_records()?
            .into_iter()
            .filter(|record| record.status == AgentRegistryStatus::Active)
        {
            let (attachment, durability) = axes
                .get(&identity.agent_id)
                .copied()
                .unwrap_or((None, None));
            if !is_persistent_independent_from_axes(&identity, attachment, durability) {
                continue;
            }
            if let Some(runtime) = self.try_get_loaded_runtime(&identity.agent_id).await {
                let observation = runtime.child_agent_summary_observation().await?;
                snapshots.push(PublicAgentActivitySnapshot {
                    agent_id: identity.agent_id,
                    status: observation.state.status.clone(),
                    active_task_count: observation.active_task_count,
                    last_runtime_failure: observation.state.last_runtime_failure.clone(),
                });
                continue;
            }
            let storage = self.agent_storage(&identity.agent_id)?;
            let state = storage
                .read_agent()?
                .unwrap_or_else(|| AgentState::new(identity.agent_id.clone()));
            let active_task_count = storage.active_task_count_for_agent(&identity.agent_id)?;
            snapshots.push(PublicAgentActivitySnapshot {
                agent_id: identity.agent_id,
                status: state.status.clone(),
                active_task_count,
                last_runtime_failure: state.last_runtime_failure,
            });
        }
        snapshots.sort_by(|left, right| left.agent_id.cmp(&right.agent_id));
        Ok(snapshots)
    }
}
