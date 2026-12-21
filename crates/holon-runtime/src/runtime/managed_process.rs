//! One original spawn responsibility, including foreground exec commands.
use crate::host::context_resources::ResourceWriteScope;
use crate::{
    runtime::resident_input_evidence::InputEvidenceScope,
    system::{
        process::{RegisteredProcessGroupProbe, RegisteredProcessGroupQuiescence},
        RunningProcess,
    },
};
use anyhow::{anyhow, ensure, Result};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

pub(in crate::runtime) struct OriginalManagedProcess {
    scope: InputEvidenceScope,
    token: String,
    attached: AtomicBool,
    not_started: AtomicBool,
    successful_exit: AtomicBool,
    group: Mutex<Option<Arc<dyn RegisteredProcessGroupProbe>>>,
    resources: Mutex<
        Option<(
            Arc<crate::host::context_resources::ContextResources>,
            ResourceWriteScope,
        )>,
    >,
}
impl OriginalManagedProcess {
    // Only the Command runner can allocate or complete this responsibility.
    pub(in crate::runtime) fn before_spawn(scope: &InputEvidenceScope) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            scope: scope.clone(),
            token: uuid::Uuid::new_v4().to_string(),
            attached: AtomicBool::new(false),
            not_started: AtomicBool::new(false),
            successful_exit: AtomicBool::new(false),
            group: Mutex::new(None),
            resources: Mutex::new(None),
        }))
    }
    pub(super) fn record_resource_start(
        &self,
        resources: Arc<crate::host::context_resources::ContextResources>,
        paths: Vec<PathBuf>,
    ) -> Result<()> {
        let scope = resources.resolve_scope(&resources.path_scope(paths))?;
        resources.invalidate(&scope)?;
        *self
            .resources
            .lock()
            .map_err(|_| anyhow!("process resource responsibility poisoned"))? =
            Some((resources, scope));
        Ok(())
    }
    pub(in crate::runtime) fn attach_original_handle(
        &self,
        process: &dyn RunningProcess,
    ) -> Result<()> {
        let mut group = self
            .group
            .lock()
            .map_err(|_| anyhow!("original process group poisoned"))?;
        ensure!(
            !self.attached.swap(true, Ordering::AcqRel),
            "original process handle attached twice"
        );
        *group = process.registered_group_probe();
        Ok(())
    }
    pub(in crate::runtime) fn record_not_started(&self) {
        self.not_started.store(true, Ordering::Release);
    }

    pub(super) fn record_successful_exit(&self) {
        if self.attached.load(Ordering::Acquire) {
            self.successful_exit.store(true, Ordering::Release);
            if let Some((resources, scope)) = self
                .resources
                .lock()
                .ok()
                .and_then(|mut resources| resources.take())
            {
                // Original OS wait is not a proof that detached descendants exited.
                let _ = resources.invalidate(&scope);
            }
        }
    }
    pub(in crate::runtime) fn scope(&self) -> &InputEvidenceScope {
        &self.scope
    }
    pub(in crate::runtime) fn token(&self) -> &str {
        &self.token
    }
    pub(in crate::runtime) fn group_is_empty(&self) -> bool {
        self.not_started.load(Ordering::Acquire)
            || (self.successful_exit.load(Ordering::Acquire)
                && self.group.lock().ok().is_some_and(|group| {
                    group
                        .as_ref()
                        .is_some_and(|p| p.observe() == RegisteredProcessGroupQuiescence::Empty)
                }))
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(all(test, unix))]
#[path = "managed_process/tests.rs"]
mod tests;
