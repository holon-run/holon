use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::types::{
    AgentsMdBudgetWarning, AgentsMdKind, AgentsMdLoadStatus, AgentsMdScope, AgentsMdSource,
    LoadedAgentsMd, AGENTS_MD_FILE_SOFT_LIMIT_CHARS,
};

const AGENTS_MD_FILENAME: &str = "AGENTS.md";
const CLAUDE_MD_FILENAME: &str = "CLAUDE.md";
const MAX_TRACKED_WARNING_AGENTS: usize = 4096;

#[derive(Default)]
pub(crate) struct AgentsMdWarningDeduper {
    last_fingerprints: Mutex<HashMap<String, [u8; 32]>>,
}

impl AgentsMdWarningDeduper {
    pub(crate) fn should_emit(&self, key: &str, warnings: &[AgentsMdBudgetWarning]) -> bool {
        let mut guard = self
            .last_fingerprints
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if warnings.is_empty() {
            guard.remove(key);
            return false;
        }
        let fingerprint = warning_fingerprint(warnings);
        if guard.get(key) == Some(&fingerprint) {
            return false;
        }
        if !guard.contains_key(key) && guard.len() >= MAX_TRACKED_WARNING_AGENTS {
            guard.clear();
        }
        guard.insert(key.to_string(), fingerprint);
        true
    }
}

fn global_warning_deduper() -> &'static AgentsMdWarningDeduper {
    static DEDUPER: OnceLock<AgentsMdWarningDeduper> = OnceLock::new();
    DEDUPER.get_or_init(AgentsMdWarningDeduper::default)
}

fn warning_fingerprint(warnings: &[AgentsMdBudgetWarning]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for warning in warnings {
        hasher.update(warning.kind.as_bytes());
        hasher.update(b"\0");
        if let Some(scope) = &warning.scope {
            hasher.update(agents_md_scope_name(scope).as_bytes());
        }
        hasher.update(b"\0");
        if let Some(path) = &warning.path {
            hasher.update(path.to_string_lossy().as_bytes());
        }
        hasher.update(b"\0");
        hasher.update(warning.char_count.to_le_bytes());
        hasher.update(warning.threshold_chars.to_le_bytes());
        hasher.update(warning.message.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().into()
}

pub fn load_agents_md(
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
) -> Result<LoadedAgentsMd> {
    let fallback_key = format!("path:{}", agent_home.display());
    load_agents_md_with_deduper(
        &fallback_key,
        user_home,
        agent_home,
        workspace_anchor,
        global_warning_deduper(),
    )
}

pub fn load_agents_md_for_agent(
    agent_id: &str,
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
) -> Result<LoadedAgentsMd> {
    load_agents_md_with_deduper(
        agent_id,
        user_home,
        agent_home,
        workspace_anchor,
        global_warning_deduper(),
    )
}

pub(crate) fn load_agents_md_with_deduper(
    dedup_key: &str,
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
    deduper: &AgentsMdWarningDeduper,
) -> Result<LoadedAgentsMd> {
    load_agents_md_with_warning_sink(
        dedup_key,
        user_home,
        agent_home,
        workspace_anchor,
        deduper,
        emit_budget_warning_logs,
    )
}

fn emit_budget_warning_logs(dedup_key: &str, warnings: &[AgentsMdBudgetWarning]) {
    for warning in warnings {
        tracing::warn!(
            agent_id = %dedup_key,
            kind = %warning.kind,
            scope = ?warning.scope,
            path = ?warning.path,
            char_count = warning.char_count,
            threshold_chars = warning.threshold_chars,
            "{}",
            warning.message
        );
    }
}

pub(crate) fn load_agents_md_with_warning_sink(
    dedup_key: &str,
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
    deduper: &AgentsMdWarningDeduper,
    mut on_emit: impl FnMut(&str, &[AgentsMdBudgetWarning]),
) -> Result<LoadedAgentsMd> {
    let (user_global_source, user_global_status) = load_user_global_agents_md(user_home)?;
    let (agent_source, agent_status) = load_agent_agents_md(agent_home)?;
    let (mut workspace_source, mut workspace_status) = load_workspace_agents_md(workspace_anchor)?;
    // Deduplicate against full raw content before applying workspace truncation
    // so an oversized shared file is still recognized as the same file.
    if let (Some(agent), Some(workspace)) = (&agent_source, &workspace_source) {
        if duplicates_agent_source(agent, workspace) {
            workspace_source = None;
            workspace_status = AgentsMdLoadStatus::DuplicateOfAgentScope;
        }
    }
    if let Some(workspace) = workspace_source.as_mut() {
        if workspace.total_chars > AGENTS_MD_FILE_SOFT_LIMIT_CHARS {
            workspace.truncate_to_budget(AGENTS_MD_FILE_SOFT_LIMIT_CHARS);
        }
    }
    let loaded = LoadedAgentsMd {
        user_global_source,
        user_global_status,
        agent_source,
        agent_status,
        workspace_source,
        workspace_status,
    };
    let warnings = loaded.budget_warnings();
    if deduper.should_emit(dedup_key, &warnings) {
        on_emit(dedup_key, &warnings);
    }
    Ok(loaded)
}

fn duplicates_agent_source(agent: &AgentsMdSource, workspace: &AgentsMdSource) -> bool {
    // Different reads of a changing file must keep both versions of the guidance.
    agent.content == workspace.content && same_instruction_file(&agent.path, &workspace.path)
}

fn same_instruction_file(agent: &Path, workspace: &Path) -> bool {
    if let (Ok(agent), Ok(workspace)) = (
        std::fs::canonicalize(agent),
        std::fs::canonicalize(workspace),
    ) {
        if agent == workspace {
            return true;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if let (Ok(agent), Ok(workspace)) = (std::fs::metadata(agent), std::fs::metadata(workspace))
        {
            return agent.dev() == workspace.dev() && agent.ino() == workspace.ino();
        }
    }
    // Identity probing is best-effort; it must not add context-build failures.
    false
}

fn load_user_global_agents_md(
    user_home: Option<&Path>,
) -> Result<(Option<AgentsMdSource>, AgentsMdLoadStatus)> {
    let Some(user_home) = user_home else {
        return Ok((None, AgentsMdLoadStatus::RootUnavailable));
    };
    let path = user_home.join(".agents").join(AGENTS_MD_FILENAME);
    load_source(AgentsMdScope::UserGlobal, AgentsMdKind::AgentsMd, &path)
}

pub(crate) fn load_agent_agents_md(
    agent_home: &Path,
) -> Result<(Option<AgentsMdSource>, AgentsMdLoadStatus)> {
    let path = agent_home.join(AGENTS_MD_FILENAME);
    load_source(AgentsMdScope::Agent, AgentsMdKind::AgentsMd, &path)
}

fn load_workspace_agents_md(
    workspace_anchor: Option<&Path>,
) -> Result<(Option<AgentsMdSource>, AgentsMdLoadStatus)> {
    let Some(workspace_anchor) = workspace_anchor else {
        return Ok((None, AgentsMdLoadStatus::RootUnavailable));
    };

    let agents_md = workspace_anchor.join(AGENTS_MD_FILENAME);
    let (source, status) =
        load_source(AgentsMdScope::Workspace, AgentsMdKind::AgentsMd, &agents_md)?;
    if source.is_some() {
        return Ok((source, status));
    }

    let claude_md = workspace_anchor.join(CLAUDE_MD_FILENAME);
    load_source(
        AgentsMdScope::Workspace,
        AgentsMdKind::ClaudeMdFallback,
        &claude_md,
    )
}

fn load_source(
    scope: AgentsMdScope,
    kind: AgentsMdKind,
    path: &Path,
) -> Result<(Option<AgentsMdSource>, AgentsMdLoadStatus)> {
    let content = match crate::diagnostics::io_probe::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok((None, AgentsMdLoadStatus::NotFound));
        }
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "failed to read {} instruction file at {}",
                    agents_md_scope_name(&scope),
                    path.display()
                )
            });
        }
    };
    let total_chars = content.chars().count();
    Ok((
        Some(AgentsMdSource {
            scope,
            kind,
            path: PathBuf::from(path),
            content,
            truncated: false,
            total_chars,
        }),
        AgentsMdLoadStatus::Loaded,
    ))
}

fn agents_md_scope_name(scope: &AgentsMdScope) -> &'static str {
    match scope {
        AgentsMdScope::UserGlobal => "user-global",
        AgentsMdScope::Agent => "agent",
        AgentsMdScope::Workspace => "workspace",
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;
