//! Public roster products assembled under each Agent's committed identity view.
use super::*;
use crate::host::agent_list_queries::roster;
use crate::runtime::agent_list_projection::{is_list_publication_candidate, AgentListUnavailable};
use std::collections::{BTreeMap, HashMap};
use std::ops::Deref;

#[derive(Debug)]
pub struct OwnedAgentListEntry {
    entry: AgentListEntry,
}

impl Deref for OwnedAgentListEntry {
    type Target = AgentListEntry;

    fn deref(&self) -> &Self::Target {
        &self.entry
    }
}

impl PartialEq for OwnedAgentListRead {
    fn eq(&self, other: &Self) -> bool {
        self.entries
            .iter()
            .map(|entry| &entry.entry)
            .eq(other.entries.iter().map(|entry| &entry.entry))
    }
}

impl PartialEq<Vec<AgentListEntry>> for OwnedAgentListRead {
    fn eq(&self, other: &Vec<AgentListEntry>) -> bool {
        self.entries
            .iter()
            .map(|entry| &entry.entry)
            .eq(other.iter())
    }
}

impl serde::Serialize for OwnedAgentListEntry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.entry.serialize(serializer)
    }
}

#[derive(Debug, serde::Serialize)]
#[serde(transparent)]
pub struct OwnedAgentListRead {
    entries: Vec<OwnedAgentListEntry>,
}

impl Deref for OwnedAgentListRead {
    type Target = [OwnedAgentListEntry];

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl IntoIterator for OwnedAgentListRead {
    type Item = OwnedAgentListEntry;
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

struct FleetWire {
    bytes: Vec<u8>,
    _entries: Vec<OwnedAgentListEntry>,
}

impl AsRef<[u8]> for FleetWire {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl OwnedAgentListRead {
    #[cfg(test)]
    pub(super) fn from_observer_entries(entries: Vec<AgentListEntry>) -> Result<Self> {
        let mut owned = Vec::with_capacity(entries.len());
        for entry in entries {
            owned.push(OwnedAgentListEntry { entry });
        }
        Ok(Self { entries: owned })
    }

    pub fn into_json_bytes(self) -> Result<tokio_util::bytes::Bytes> {
        if self.entries.is_empty() {
            return Ok(tokio_util::bytes::Bytes::from_static(b"[]"));
        }
        let bytes = serde_json::to_vec(&self)?;
        Ok(tokio_util::bytes::Bytes::from_owner(FleetWire {
            bytes,
            _entries: self.entries,
        }))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct AgentListFilter {
    /// Strict canonical lineage-parent filter (same lineage source as `agent tree`;
    /// never matches supervision-only children).
    pub lineage_parent: Option<String>,
    /// Strict direct supervision filter (non-recursive; includes alive non-hot children).
    pub supervisor_id: Option<String>,
    /// Include alive non-hot visible entries excluded from the default hot roster
    /// (excludes deleted/retired identities and never expands authorization).
    pub include_all: bool,
}

impl RuntimeHost {
    pub async fn list_agent_entries(&self) -> Result<OwnedAgentListRead> {
        self.list_agent_entries_filtered(&AgentListFilter::default())
            .await
    }

    pub async fn list_agent_entries_for_parent(
        &self,
        parent_agent_id: Option<&str>,
    ) -> Result<OwnedAgentListRead> {
        self.list_agent_entries_for_parent_in(parent_agent_id, self.runtime_db())
            .await
    }

    pub async fn list_agent_entries_for_parent_in(
        &self,
        parent_agent_id: Option<&str>,
        db: &RuntimeDb,
    ) -> Result<OwnedAgentListRead> {
        let filter = AgentListFilter {
            lineage_parent: parent_agent_id.map(str::to_owned),
            supervisor_id: None,
            include_all: false,
        };
        self.list_agent_entries_filtered_in(&filter, db).await
    }

    pub async fn list_agent_entries_filtered(
        &self,
        filter: &AgentListFilter,
    ) -> Result<OwnedAgentListRead> {
        self.list_agent_entries_filtered_in(filter, self.runtime_db())
            .await
    }

    pub async fn list_agent_entries_filtered_in(
        &self,
        filter: &AgentListFilter,
        db: &RuntimeDb,
    ) -> Result<OwnedAgentListRead> {
        use holon_domain::AgentLifecycleAttachment as Attachment;

        db.check_read_scope()?;
        let identities = self.inner.registry.agent_identity_reads(|record| {
            if !is_list_publication_candidate(record) {
                return false;
            }
            if filter.supervisor_id.is_none() {
                if let Some(parent) = filter.lineage_parent.as_deref() {
                    if record.ownership() == AgentOwnership::SelfOwned {
                        if let Some(legacy_parent) = record
                            .lineage_parent_agent_id
                            .as_deref()
                            .or(record.parent_agent_id.as_deref())
                        {
                            if record.agent_id != parent && legacy_parent != parent {
                                return false;
                            }
                        }
                    }
                }
            }
            true
        })?;
        let live = self.inner.roster_attention.snapshot();
        let mut observed = Vec::with_capacity(identities.len());
        for identity in identities {
            db.check_read_scope()?;
            let ((projection, observation), runtime) =
                {
                    let registry = db.wait_for_memory_lock(self.inner.runtimes.read()).await?;
                    let runtime = registry
                        .agents
                        .get(&identity.agent_id)
                        .filter(|entry| !entry.task.is_finished())
                        .map(|entry| &entry.runtime);
                    if !self.inner.registry.matches_agent_identity(&identity)
                        || runtime.is_some_and(|runtime| {
                            runtime.instance_incarnation() != identity.incarnation
                        })
                    {
                        trace_unavailable_member(&identity, AgentListUnavailable::IdentityChanged);
                        return Err(anyhow::Error::new(AgentListUnavailable::IdentityChanged)
                            .context(crate::runtime_db::RuntimeDbRetryableError::new(
                                "observer publication",
                                db.path(),
                                "Agent list identity changed",
                            )));
                    }
                    let projection = match self.inner.mutation_owners.agent_list_projection(
                        &identity,
                        runtime.map(|runtime| runtime.instance_owner_epoch()),
                        db,
                    ) {
                        Ok(projection) => projection,
                        Err(error) => {
                            db.check_read_scope()?;
                            if let Some(reason) = error.downcast_ref::<AgentListUnavailable>() {
                                trace_unavailable_member(&identity, *reason);
                            }
                            return Err(error);
                        }
                    };
                    (projection, runtime.cloned())
                };
            let loaded = runtime.is_some();
            let hot = projection.is_hot(&identity, loaded, live.get(&identity.agent_id));
            if identity.status == AgentRegistryStatus::Deleting && !hot {
                continue;
            }
            observed.push((identity, projection, observation, runtime, hot));
        }

        let graph: BTreeMap<String, (Attachment, Option<&str>)> = observed
            .iter()
            .map(|(identity, projection, ..)| {
                let meta = projection.roster_meta();
                (
                    identity.agent_id.clone(),
                    (
                        meta.effective_attachment(identity),
                        meta.direct_supervisor_agent_id.as_deref(),
                    ),
                )
            })
            .collect();
        let roots: HashMap<String, Option<String>> = roster::resolve_root_supervisors(&graph)
            .into_iter()
            .map(|(id, root)| (id.to_owned(), root.map(str::to_owned)))
            .collect();
        let mut folded_counts: HashMap<String, usize> = HashMap::new();
        for (identity, projection, _, _, hot) in &observed {
            if identity.status == AgentRegistryStatus::Active
                && projection.roster_meta().effective_attachment(identity)
                    == Attachment::SupervisionAttached
                && !hot
            {
                if let Some(root) = roots.get(&identity.agent_id).and_then(|root| root.as_ref()) {
                    *folded_counts.entry(root.clone()).or_default() += 1;
                }
            }
        }

        let include_non_hot = filter.include_all || filter.supervisor_id.is_some();
        let mut entries = Vec::with_capacity(observed.len());
        for (identity, projection, observation, runtime, hot) in observed {
            db.check_read_scope()?;
            if !hot && !include_non_hot {
                continue;
            }
            let meta = projection.roster_meta();
            let attachment = meta.effective_attachment(&identity);
            let effective_lineage_parent = meta.effective_lineage_parent(&identity);
            if let Some(lineage_parent) = filter.lineage_parent.as_deref() {
                if effective_lineage_parent != Some(lineage_parent) {
                    continue;
                }
            }
            if let Some(supervisor_id) = filter.supervisor_id.as_deref() {
                if attachment != Attachment::SupervisionAttached
                    || meta.direct_supervisor_agent_id.as_deref() != Some(supervisor_id)
                {
                    continue;
                }
            }
            let loaded = runtime.is_some();
            let acp_model = if !projection.execution_driver().is_native() {
                let acp_config = &self.config().stored_config.runtime.acp;
                let agent_home = self.agent_data_dir(&identity.agent_id);
                let (root, access) = projection
                    .workspace_execution_root_and_access(&identity.agent_id, agent_home.as_path());
                let cache_key = crate::runtime::acp_model::resolve_acp_model_cache_key(
                    projection.execution_driver(),
                    acp_config,
                    Some(root),
                    access,
                );
                let request =
                    db.acp_model_request_scoped(&identity.agent_id, identity.incarnation)?;
                let cached_choices = cache_key
                    .as_ref()
                    .and_then(|key| self.acp_model_cache().get(key));
                let last_confirmed = crate::runtime::acp_model::LastConfirmedAcpState {
                    model: projection.acp_last_confirmed_model().map(str::to_owned),
                    thinking_level: projection
                        .acp_last_confirmed_thinking_level()
                        .map(str::to_owned),
                };
                Some(if let Some(runtime) = runtime.as_ref() {
                    runtime.live_acp_model_view(
                        projection.execution_driver(),
                        last_confirmed,
                        request,
                        cached_choices,
                    )
                } else {
                    crate::runtime::acp_model::build_model_view(
                        projection.execution_driver(),
                        last_confirmed,
                        acp_config,
                        request,
                        None,
                        cached_choices,
                    )
                })
            } else {
                None
            };
            let mut entry = if let Some(runtime) = runtime {
                runtime.agent_list_entry_from_projection(&identity, &projection, acp_model)?
            } else {
                projection.to_entry(
                    &identity,
                    false,
                    self.inner.registry.model_catalog().as_ref(),
                    &self.config().default_agent_id,
                    acp_model,
                )?
            };
            if entry.identity.lineage_parent_agent_id.is_none() {
                entry.identity.lineage_parent_agent_id =
                    effective_lineage_parent.map(str::to_owned);
            }
            entry.observation = Some(observation);
            entry.roster.lifecycle_attachment = attachment;
            entry.roster.direct_supervisor_agent_id = meta.direct_supervisor_agent_id.clone();
            entry.roster.root_supervisor_agent_id =
                roots.get(&identity.agent_id).cloned().flatten();
            entry.roster.operator_attention = projection.effective_attention(
                identity.status,
                loaded,
                live.get(&identity.agent_id),
            );
            entry.roster.folded_subagent_count =
                folded_counts.get(&identity.agent_id).copied().unwrap_or(0);
            db.check_read_scope()?;
            entries.push(OwnedAgentListEntry { entry });
        }
        // Inventory is already ordered by its unique canonical ID.
        db.check_read_scope()?;
        Ok(OwnedAgentListRead { entries })
    }
}

fn trace_unavailable_member(identity: &AgentIdentityRecord, reason: AgentListUnavailable) {
    tracing::warn!(
        route = "/agents/list",
        agent_id = %identity.agent_id,
        incarnation = identity.incarnation,
        identity_revision = identity.revision,
        reason = %reason,
        "Agent list member unavailable; refusing an incomplete list"
    );
}

mod tree;
pub use tree::OwnedAgentTreeRead;

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
#[path = "agent_list_read_tests.rs"]
mod tests;
