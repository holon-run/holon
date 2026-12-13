use super::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

struct RosterMemberFacts {
    state: AgentState,
    state_posture: Option<crate::types::AgentPostureProjection>,
}

fn roster_member_facts(
    db: &RuntimeDb,
    transaction: &rusqlite::Transaction<'_>,
    rows: &[crate::runtime_db::AgentRosterRow],
) -> Result<(
    Vec<RosterMemberFacts>,
    HashMap<String, crate::runtime_db::agent_list::AgentPostureFacts>,
    BTreeMap<String, crate::types::WorkspaceEntry>,
)> {
    let mut members = Vec::new();
    members.try_reserve_exact(rows.len())?;
    let mut work_agents = Vec::new();
    for row in rows {
        db.check_read_cancellation()?;
        let state = match row.agent_state_json.as_deref() {
            Some(payload) => {
                let mut state: AgentState = serde_json::from_str(payload).map_err(|error| {
                    anyhow!(
                        "unreadable roster agent state payload for {}: {error}",
                        row.agent_id
                    )
                })?;
                anyhow::ensure!(
                    state.id == row.agent_id,
                    "roster state scope differs for {}",
                    row.agent_id
                );
                state.pending = row.pending_input_count;
                state
            }
            None => try_stopped_unloaded_agent(&row.agent_id)?,
        };
        let state_posture =
            crate::storage::derive_agent_posture_from_state(&state, row.pending_input_count > 0)?;
        if state_posture.is_none() {
            work_agents.push(row.agent_id.as_str());
        }
        members.push(RosterMemberFacts {
            state,
            state_posture,
        });
    }

    let workspace_ids = members
        .iter()
        .flat_map(|member| secondary_workspace_ids(&member.state))
        .collect();
    let work =
        holon_storage::agent_registry::list::collect_roster_work_facts(transaction, &work_agents)?;
    let workspaces =
        holon_storage::workspace_context::workspace_entries_for_ids(transaction, &workspace_ids)?;
    Ok((members, work, workspaces))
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
) -> Result<AgentListEntry> {
    let model = crate::runtime::try_agent_model_list_summary_for_catalog(catalog, &agent)?;
    let waiting_reason = crate::runtime::lightweight_agent_list_waiting_reason(&agent);
    Ok(AgentListEntry {
        observation: None,
        identity: AgentIdentityView::from_owned_record(identity, default_agent_id),
        lifecycle: holon_domain::AgentLifecycleHint::from_status(&agent.id, agent.status.clone()),
        status: agent.status,
        scheduling_posture,
        pending: agent.pending,
        current_run_id: agent.current_run_id,
        waiting_reason,
        model,
        active_workspace_entry: agent
            .active_workspace_entry
            .map(crate::types::ActiveWorkspaceEntry::without_projection_metadata),
        attached_workspaces,
    })
}

impl RuntimeHost {
    pub async fn list_agents(&self) -> Result<Vec<crate::runtime::OwnedAgentSummaryRead>> {
        let mut summaries = Vec::new();
        let identities = self.inner.registry.agent_identity_reads(|record| {
            record.status == AgentRegistryStatus::Active
                && record.visibility == AgentVisibility::Public
        })?;
        for identity in identities {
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
        Ok(self
            .agent_identity_records()?
            .into_iter()
            .filter(|record| {
                record.status == AgentRegistryStatus::Active
                    && record.visibility == AgentVisibility::Public
                    && parent_agent_id.map_or(true, |parent| {
                        record
                            .lineage_parent_agent_id
                            .as_deref()
                            .or(record.parent_agent_id.as_deref())
                            == Some(parent)
                    })
            })
            .collect())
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
        AgentListEntry {
            observation: None,
            identity: AgentIdentityView::from_record(identity, &self.config().default_agent_id),
            lifecycle: AgentLifecycleHint::from_status(&agent.id, agent.status.clone()),
            status: agent.status,
            scheduling_posture,
            pending: agent.pending,
            current_run_id: agent.current_run_id,
            waiting_reason,
            model: (&model).into(),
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
        Ok(AgentListEntry {
            observation: None,
            identity: AgentIdentityView::from_record(identity, &self.config().default_agent_id),
            lifecycle: holon_domain::AgentLifecycleHint::from_status(
                &agent.id,
                agent.status.clone(),
            ),
            status: agent.status,
            scheduling_posture,
            pending: agent.pending,
            current_run_id: agent.current_run_id,
            waiting_reason,
            model,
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
        let (rows, (members, mut work, workspaces)) =
            db.read_agent_roster_snapshot(|tx, rows| {
                let facts = roster_member_facts(db, tx, &rows.rows)?;
                Ok((rows, facts))
            })?;
        let config = self.config();
        let catalog = crate::config::ModelListCatalog::from_config(&config);
        let mut agents = Vec::new();
        agents.try_reserve_exact(rows.rows.len())?;
        for (row, member) in rows.rows.into_iter().zip(members) {
            db.check_read_cancellation()?;
            let identity: AgentIdentityRecord =
                serde_json::from_str(&row.identity_json).map_err(|error| {
                    anyhow!(
                        "unreadable roster identity payload for {}: {error}",
                        row.agent_id
                    )
                })?;
            anyhow::ensure!(
                identity.agent_id == row.agent_id,
                "roster identity scope differs for {}",
                row.agent_id
            );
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
            let state = member.state;
            let posture = match member.state_posture {
                Some(posture) => posture,
                None => crate::storage::derive_roster_work_posture(
                    &state,
                    work.remove(&row.agent_id)
                        .context("missing roster work facts")?,
                )?,
            };
            let mut seen = BTreeSet::new();
            let attached_workspaces = secondary_workspace_ids(&state)
                .filter(|id| seen.insert(*id))
                .filter_map(|id| workspaces.get(id).cloned().map(Into::into))
                .collect();
            let agent = agent_list_entry_from_snapshot_facts(
                identity,
                state,
                catalog,
                &config.default_agent_id,
                posture,
                attached_workspaces,
            )?;
            agents.push(AgentRosterEntryData {
                agent,
                event_head_seq: row.event_head_seq,
                oldest_retained_seq: row.oldest_retained_seq,
                latest_brief,
            });
        }
        db.check_read_scope()?;
        Ok(AgentRosterSnapshotData {
            runtime_id: rows.runtime_id,
            event_log_epoch: rows.event_log_epoch,
            visibility_policy_generation: rows.visibility_policy_generation,
            agents,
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
        let agent =
            self.agent_list_entry_from_committed_state_in(identity, agent_state, catalog, db)?;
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
        agent_list_entry_from_snapshot_facts(
            identity,
            agent,
            catalog,
            &self.config().default_agent_id,
            scheduling_posture,
            attached_workspaces,
        )
    }

    pub async fn public_agent_activity_snapshots(
        &self,
    ) -> Result<Vec<PublicAgentActivitySnapshot>> {
        let mut snapshots = Vec::new();
        for identity in self.agent_identity_records()?.into_iter().filter(|record| {
            record.status == AgentRegistryStatus::Active
                && record.visibility == AgentVisibility::Public
        }) {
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
