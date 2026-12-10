//! Operator visibility differs from the public list.
use super::*;

#[derive(Debug, serde::Serialize)]
#[serde(transparent)]
pub struct OwnedAgentTreeRead {
    tree: AgentTreeProjection,
}

impl Deref for OwnedAgentTreeRead {
    type Target = AgentTreeProjection;

    fn deref(&self) -> &Self::Target {
        &self.tree
    }
}

struct TreeWire {
    bytes: Vec<u8>,
    _tree: AgentTreeProjection,
}

impl AsRef<[u8]> for TreeWire {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl OwnedAgentTreeRead {
    pub fn into_json_bytes(self) -> Result<tokio_util::bytes::Bytes> {
        if self.tree.roots.is_empty() {
            return Ok(tokio_util::bytes::Bytes::from_static(b"{\"roots\":[]}"));
        }
        let bytes = serde_json::to_vec(&self.tree)?;
        Ok(tokio_util::bytes::Bytes::from_owner(TreeWire {
            bytes,
            _tree: self.tree,
        }))
    }

    #[cfg(test)]
    pub(crate) fn into_agent_entries(self) -> Vec<AgentListEntry> {
        self.tree.into_agent_entries()
    }
}

impl RuntimeHost {
    pub(in crate::host) async fn read_agent_tree(&self) -> Result<OwnedAgentTreeRead> {
        let identities = self
            .inner
            .registry
            .agent_identity_reads(|identity| identity.status == AgentRegistryStatus::Active)?;
        let active_agent_ids = identities
            .iter()
            .map(|identity| identity.agent_id.clone())
            .collect::<HashSet<_>>();
        let mut nodes = HashMap::new();
        let mut children_by_parent = HashMap::<String, Vec<String>>::new();
        let mut root_ids = Vec::new();
        for identity in identities {
            let agent = if let Some(runtime) = self.try_get_loaded_runtime(&identity.agent_id).await
            {
                runtime.agent_tree_entry_read(&identity).await?
            } else {
                self.agent_list_entry_from_storage(&identity)?
            };
            let canonical_relations = self
                .runtime_db()
                .agent_canonical_relations()
                .latest(&identity.agent_id)?
                .with_context(|| {
                    format!(
                        "missing canonical relations for active agent {}",
                        identity.agent_id
                    )
                })?;
            let parent = canonical_relations
                .lineage
                .as_ref()
                .map(|lineage| &lineage.parent_agent_id)
                .filter(|parent| active_agent_ids.contains(*parent));
            if let Some(parent) = parent {
                children_by_parent
                    .entry(parent.clone())
                    .or_default()
                    .push(identity.agent_id.clone());
            } else {
                root_ids.push(identity.agent_id.clone());
            }
            nodes.insert(
                identity.agent_id,
                AgentTreeNode {
                    agent,
                    canonical_relations,
                    children: Vec::new(),
                },
            );
        }
        root_ids.sort();
        for children in children_by_parent.values_mut() {
            children.sort();
        }
        let mut roots = Vec::new();
        for id in root_ids {
            if let Some(root) =
                build_agent_tree_node(&id, &mut nodes, &children_by_parent, &mut HashSet::new())
            {
                roots.push(root);
            }
        }
        let mut remaining = nodes.keys().cloned().collect::<Vec<_>>();
        remaining.sort();
        for id in remaining {
            if let Some(root) =
                build_agent_tree_node(&id, &mut nodes, &children_by_parent, &mut HashSet::new())
            {
                roots.push(root);
            }
        }
        Ok(OwnedAgentTreeRead {
            tree: AgentTreeProjection { roots },
        })
    }
}

fn build_agent_tree_node(
    agent_id: &str,
    nodes: &mut HashMap<String, AgentTreeNode>,
    children_by_parent: &HashMap<String, Vec<String>>,
    visiting: &mut HashSet<String>,
) -> Option<AgentTreeNode> {
    if !visiting.insert(agent_id.to_string()) {
        return None;
    }
    let mut node = nodes.remove(agent_id)?;
    if let Some(child_ids) = children_by_parent.get(agent_id) {
        for child_id in child_ids {
            if let Some(child) =
                build_agent_tree_node(child_id, nodes, children_by_parent, visiting)
            {
                node.children.push(child);
            }
        }
    }
    visiting.remove(agent_id);
    Some(node)
}
