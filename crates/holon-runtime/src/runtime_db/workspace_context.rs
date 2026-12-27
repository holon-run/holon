//! Current workspace material shared by the loaded runtimes of one database.

use std::sync::{RwLock, TryLockError};

use anyhow::{Context, Result};
use rusqlite::Transaction;

use holon_storage::workspace_context::WorkspaceContextPublication;
pub(crate) use holon_storage::workspace_context::{WorkspaceContext, WorkspaceContextChange};

use super::blocking::at_blocking_boundary;
use super::{persistence_certainty, PersistenceCertainty, RuntimeDb, RuntimeDbRetryableError};

impl RuntimeDb {
    fn workspace_context_publication(&self) -> &RwLock<WorkspaceContextPublication> {
        self.writer.workspace_context()
    }

    pub fn prepare_workspace_context(&self) -> Result<()> {
        at_blocking_boundary(|| {
            let slot = self.workspace_context_publication();
            let ready = matches!(
                *slot
                    .read()
                    .ok()
                    .context("workspace context publication poisoned")?,
                WorkspaceContextPublication::Ready(_)
            );
            if !ready {
                let mut publication = slot
                    .write()
                    .ok()
                    .context("workspace context publication poisoned")?;
                if !matches!(*publication, WorkspaceContextPublication::Ready(_)) {
                    *publication =
                        WorkspaceContextPublication::Ready(self.load_workspace_context()?);
                }
            }
            Ok(())
        })
    }

    fn load_workspace_context(&self) -> Result<WorkspaceContext> {
        self.read_for_preparation(|tx| WorkspaceContext::load(tx))
    }

    pub fn agent_workspace_registry_entries(
        &self,
        agent: &crate::types::AgentState,
    ) -> Result<Vec<crate::types::WorkspaceEntry>> {
        self.with_workspace_context(|context| {
            let mut entries = Vec::new();
            let mut selected = std::collections::HashSet::new();
            let workspace_ids = agent
                .active_workspace_entry
                .iter()
                .map(|entry| entry.workspace_id.as_str())
                .chain(agent.attached_workspaces.iter().map(String::as_str));
            for workspace_id in workspace_ids {
                self.check_read_cancellation()?;
                if selected.insert(workspace_id) {
                    if let Some(entry) = context.entry(workspace_id)? {
                        entries.push(entry.clone());
                    }
                }
            }
            Ok(entries)
        })
    }

    pub fn agent_secondary_workspace_list_entries(
        &self,
        agent: &crate::types::AgentState,
    ) -> Vec<crate::types::AgentListWorkspaceEntry> {
        if agent.attached_workspaces.is_empty() {
            return Vec::new();
        }
        let active_id = agent
            .active_workspace_entry
            .as_ref()
            .map(|entry| entry.workspace_id.as_str());
        let Ok(entries) = self.agent_workspace_registry_entries(agent) else {
            return Vec::new();
        };
        entries
            .into_iter()
            .filter(|entry| Some(entry.workspace_id.as_str()) != active_id)
            .map(crate::types::AgentListWorkspaceEntry::from)
            .collect()
    }

    #[cfg(feature = "http-test-support")]
    pub fn check_workspace_context_for_test(&self) -> Result<()> {
        self.with_workspace_context(|_| Ok(()))
    }

    /// Read visible `execution_root_entries` and only their referenced
    /// (`attached ∪ visible_roots`) `workspace_entries` inside one short
    /// `DEFERRED` read transaction on the reader pool, releasing the SQLite
    /// snapshot before any async Git or filesystem probes (#5981).
    pub(crate) fn load_workspace_state_records(
        &self,
        agent_id: &str,
        identity_incarnation: u64,
        attached_workspaces: &[String],
        active_projection: Option<(&str, &str)>,
        include_removed: bool,
    ) -> Result<(
        Vec<crate::types::WorkspaceEntry>,
        Vec<crate::types::ExecutionRootEntry>,
    )> {
        self.with_read(|connection| {
            let tx = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)
                .context("begin workspace_state short read snapshot")?;
            let execution_roots = {
                let mut timer =
                    crate::diagnostics::attribution::WORKSPACE_STATE_ROOT_RECORDS.start();
                let roots =
                    holon_storage::workspace_context::visible_execution_roots_for_workspace_state_on(
                        &tx,
                        agent_id,
                        identity_incarnation,
                        attached_workspaces,
                        active_projection,
                        include_removed,
                    )?;
                timer.rows(roots.len());
                roots
            };
            let workspaces = {
                let mut timer =
                    crate::diagnostics::attribution::WORKSPACE_STATE_WORKSPACE_RECORDS.start();
                let mut ids = std::collections::BTreeSet::new();
                for id in attached_workspaces {
                    ids.insert(id.as_str());
                }
                for entry in &execution_roots {
                    ids.insert(entry.workspace_id.as_str());
                }
                let map = holon_storage::workspace_context::workspace_entries_for_ids(&tx, &ids)?;
                let workspaces: Vec<crate::types::WorkspaceEntry> = map.into_values().collect();
                timer.rows(workspaces.len());
                workspaces
            };
            Ok((workspaces, execution_roots))
        })
    }

    /// The callback only copies selected material; contention never waits on a writer.
    pub(crate) fn with_workspace_context<T>(
        &self,
        capture: impl FnOnce(&WorkspaceContext) -> Result<T>,
    ) -> Result<T> {
        let slot = self.workspace_context_publication();
        let publication = match slot.try_read() {
            Ok(publication) => publication,
            Err(TryLockError::WouldBlock) => {
                return Err(RuntimeDbRetryableError::new(
                    "workspace context publication",
                    self.path(),
                    "workspace registry publication is busy",
                )
                .into());
            }
            Err(TryLockError::Poisoned(_)) => {
                anyhow::bail!("workspace context publication poisoned")
            }
        };
        let WorkspaceContextPublication::Ready(current) = &*publication else {
            return Err(RuntimeDbRetryableError::new(
                "workspace context publication",
                self.path(),
                "workspace registry requires preparation",
            )
            .into());
        };
        capture(current)
    }

    #[cfg(any(all(test, holon_lib_test_shard = "c"), feature = "http-test-support"))]
    pub fn hold_workspace_context_publication_for_test(&self) -> impl Drop + '_ {
        self.workspace_context_publication().write().unwrap()
    }

    /// Only workspace writers take this gate. It spans the SQL commit and
    /// publication so no capture can observe a committed write's old view.
    pub(super) fn write_workspace_context<T>(
        &self,
        mut write: impl FnMut(&Transaction<'_>, bool) -> Result<(T, Option<WorkspaceContextChange>)>,
    ) -> Result<T> {
        at_blocking_boundary(|| {
            let mut publication = self
                .workspace_context_publication()
                .write()
                .ok()
                .context("workspace context publication poisoned")?;
            if matches!(*publication, WorkspaceContextPublication::NeedsReload) {
                *publication = WorkspaceContextPublication::Ready(self.load_workspace_context()?);
            }
            let ready = matches!(*publication, WorkspaceContextPublication::Ready(_));
            match self.transaction(|tx| write(tx, ready)) {
                Ok((value, change)) => {
                    if let (WorkspaceContextPublication::Ready(current), Some(change)) =
                        (&mut *publication, change)
                    {
                        current.apply(change);
                    }
                    Ok(value)
                }
                Err(error) => {
                    if ready
                        && persistence_certainty(&error)
                            != Some(PersistenceCertainty::DefinitelyNotCommitted)
                    {
                        *publication = WorkspaceContextPublication::NeedsReload;
                        match self.load_workspace_context() {
                            Ok(current) => {
                                *publication = WorkspaceContextPublication::Ready(current)
                            }
                            Err(reload) => {
                                tracing::warn!(error = %reload, "workspace context reload failed");
                            }
                        }
                    }
                    Err(error)
                }
            }
        })
    }
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
mod tests;
