//! Public roster products assembled under each Agent's committed identity view.
use super::*;
use crate::runtime::agent_list_projection::{uses_legacy_list_publication, AgentListUnavailable};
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

impl RuntimeHost {
    pub async fn list_agent_entries(&self) -> Result<OwnedAgentListRead> {
        self.list_agent_entries_for_parent(None).await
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
        db.check_read_scope()?;
        let members = self.committed_agent_list(db, parent_agent_id)?;
        let mut entries = Vec::with_capacity(members.len());
        for (identity, committed) in members {
            db.check_read_scope()?;
            if !uses_legacy_list_publication(&identity)
                || committed.roster.lifecycle_attachment
                    != holon_domain::AgentLifecycleAttachment::Independent
            {
                entries.push(OwnedAgentListEntry { entry: committed });
                continue;
            }
            // Legacy published Independent entries retain their observation
            // fence; the committed roster owns membership and relationship data.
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
            let mut entry = if let Some(runtime) = runtime {
                runtime.agent_list_entry_from_projection(&identity, &projection)?
            } else {
                projection.to_entry(
                    &identity,
                    false,
                    self.inner.registry.model_catalog().as_ref(),
                    &self.config().default_agent_id,
                )?
            };
            entry.observation = Some(observation);
            entry.roster = committed.roster;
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
