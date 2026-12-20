use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::types::{
    AgentsMdKind, AgentsMdLoadStatus, AgentsMdScope, AgentsMdSource, LoadedAgentsMd,
};

const AGENTS_MD_FILENAME: &str = "AGENTS.md";
const CLAUDE_MD_FILENAME: &str = "CLAUDE.md";

pub fn load_agents_md(
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
) -> Result<LoadedAgentsMd> {
    let (user_global_source, user_global_status) = load_user_global_agents_md(user_home)?;
    let (agent_source, agent_status) = load_agent_agents_md(agent_home)?;
    let (mut workspace_source, mut workspace_status) = load_workspace_agents_md(workspace_anchor)?;
    if let (Some(agent), Some(workspace)) = (&agent_source, &workspace_source) {
        if duplicates_agent_source(agent, workspace) {
            workspace_source = None;
            workspace_status = AgentsMdLoadStatus::DuplicateOfAgentScope;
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
    for warning in loaded.budget_warnings() {
        tracing::warn!(
            kind = %warning.kind,
            scope = ?warning.scope,
            path = ?warning.path,
            char_count = warning.char_count,
            threshold_chars = warning.threshold_chars,
            "{}",
            warning.message
        );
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

fn load_agent_agents_md(agent_home: &Path) -> Result<(Option<AgentsMdSource>, AgentsMdLoadStatus)> {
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
    Ok((
        Some(AgentsMdSource {
            scope,
            kind,
            path: PathBuf::from(path),
            content,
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
