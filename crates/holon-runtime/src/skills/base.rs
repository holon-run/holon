use crate::{
    agent_package_io::RuntimePackageIo,
    types::{
        ActiveSkillRecord, SkillCatalogEntry, SkillInstallMode, SkillRootRegistration, SkillScope,
        SkillsRuntimeView,
    },
};
use anyhow::Result;
use holon_agent_templates::skills as package;
use std::path::Path;

#[cfg(test)]
pub(crate) use package::skill_root_id_for_scope;

pub use package::EffectiveSkillCatalog;
pub(crate) use package::{
    catalog_only_workspace_diagnostics, skill_root_id, skill_wins_catalog_selection,
    workspace_catalog_only_root, workspace_skill_from_root, SKILL_ROOT_SUFFIXES,
};
pub use package::{
    disable_agent_skill, effective_skill_root_registrations, find_skill_by_entrypoint,
    find_skill_by_script_path, skill_root_registration, uninstall_skill,
    AgentSkillUninstallOutcome, EffectiveSkillSource, GithubSkillInstallRequest,
    InstalledSkillView, RemoteSkillInstallFailed, RemoteSkillInstallTimedOut, SkillInstallConflict,
    SkillLibraryCheckResult, SkillLibraryReconcileResult, SkillLibraryUpdateProgress,
    SkillLibraryUpdateResult, SkillLibraryUpdateState, SkillLibraryUpdateStatus,
    SkillUninstallError, SkillVisibility, REMOTE_SKILL_INSTALL_TIMEOUT_SECONDS,
};
pub use package::{
    existing_skill_roots, user_global_skill_root_candidates, RemoteSkillArchiveFetchFailed,
    COMPAT_SKILL_ROOT_SUFFIXES,
};

pub fn load_skills_runtime_view(
    visibility: SkillVisibility,
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
    active_skills: &[ActiveSkillRecord],
) -> Result<SkillsRuntimeView> {
    package::load_skills_runtime_view(
        &RuntimePackageIo,
        visibility,
        user_home,
        agent_home,
        workspace_anchor,
        active_skills,
    )
}

pub fn load_catalog_for_scope(scope: SkillScope, root: &Path) -> Result<Vec<SkillCatalogEntry>> {
    package::load_catalog_for_scope(&RuntimePackageIo, scope, root)
}

pub(crate) fn load_catalog_for_root(
    scope: SkillScope,
    root: &Path,
    root_id: String,
) -> Result<Vec<SkillCatalogEntry>> {
    package::load_catalog_for_root(&RuntimePackageIo, scope, root, root_id)
}

pub fn skills_runtime_view_from_catalog(
    catalog: EffectiveSkillCatalog,
    roots: &[SkillRootRegistration],
    active_skills: &[ActiveSkillRecord],
) -> Result<SkillsRuntimeView> {
    package::skills_runtime_view_from_catalog(&RuntimePackageIo, catalog, roots, active_skills)
}

pub fn add_github_remote_skills_to_library(
    user_home: &Path,
    requests: &[GithubSkillInstallRequest],
) -> Result<Vec<String>> {
    package::add_github_remote_skills_to_library(&RuntimePackageIo, user_home, requests)
}

pub fn install_skill(agent_home: &Path, kind: &crate::types::SkillInstallKind) -> Result<String> {
    package::install_skill(&RuntimePackageIo, agent_home, kind)
}

pub fn install_skill_with_user_home(
    agent_home: &Path,
    user_home: Option<&Path>,
    kind: &crate::types::SkillInstallKind,
) -> Result<String> {
    package::install_skill_with_user_home(&RuntimePackageIo, agent_home, user_home, kind)
}

pub fn add_library_skill(
    user_home: &Path,
    kind: &crate::types::SkillInstallKind,
) -> Result<String> {
    package::add_library_skill(&RuntimePackageIo, user_home, kind)
}

pub fn enable_agent_skill(
    agent_home: &Path,
    user_home: Option<&Path>,
    name: &str,
    mode: &SkillInstallMode,
) -> Result<String> {
    package::enable_agent_skill(&RuntimePackageIo, agent_home, user_home, name, mode)
}

pub fn uninstall_agent_skill_with_context(
    visibility: SkillVisibility,
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
    name: &str,
) -> Result<AgentSkillUninstallOutcome> {
    package::uninstall_agent_skill_with_context(
        &RuntimePackageIo,
        visibility,
        user_home,
        agent_home,
        workspace_anchor,
        name,
    )
}

pub fn disable_agent_skill_with_context(
    visibility: SkillVisibility,
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
    name: &str,
) -> Result<AgentSkillUninstallOutcome> {
    package::disable_agent_skill_with_context(
        &RuntimePackageIo,
        visibility,
        user_home,
        agent_home,
        workspace_anchor,
        name,
    )
}

pub fn remove_library_skill(user_home: &Path, name: &str) -> Result<()> {
    package::remove_library_skill(&RuntimePackageIo, user_home, name)
}

pub fn check_library_skills(
    user_home: &Path,
    name_filter: Option<&str>,
) -> Result<SkillLibraryCheckResult> {
    package::check_library_skills(&RuntimePackageIo, user_home, name_filter)
}

pub fn reconcile_library_skills(
    user_home: &Path,
    name_filter: Option<&str>,
) -> Result<SkillLibraryReconcileResult> {
    package::reconcile_library_skills(&RuntimePackageIo, user_home, name_filter)
}

pub fn update_library_skills(
    user_home: &Path,
    name_filter: Option<&str>,
) -> Result<SkillLibraryUpdateResult> {
    package::update_library_skills(&RuntimePackageIo, user_home, name_filter)
}

pub fn update_library_skills_with_progress(
    user_home: &Path,
    name_filter: Option<&str>,
    mut on_progress: impl FnMut(SkillLibraryUpdateProgress),
) -> Result<SkillLibraryUpdateResult> {
    package::update_library_skills_with_progress(
        &RuntimePackageIo,
        user_home,
        name_filter,
        &mut on_progress,
    )
}

pub fn list_installed_skills(agent_home: &Path) -> Result<Vec<InstalledSkillView>> {
    package::list_installed_skills(&RuntimePackageIo, agent_home)
}

#[cfg(all(test, holon_lib_test_shard = "c"))]
mod tests;
