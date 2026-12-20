use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Soft warning threshold (characters) for a single AGENTS.md layer.
/// Content is never silently truncated.
pub const AGENTS_MD_FILE_SOFT_LIMIT_CHARS: usize = 16_000;
/// Soft warning threshold (characters) for all three AGENTS.md layers combined.
/// Content is never silently truncated.
pub const AGENTS_MD_TOTAL_SOFT_LIMIT_CHARS: usize = 32_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentsMdBudgetWarning {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<AgentsMdScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub char_count: usize,
    pub threshold_chars: usize,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentsMdScope {
    #[serde(alias = "global")]
    UserGlobal,
    Agent,
    Workspace,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentsMdKind {
    AgentsMd,
    ClaudeMdFallback,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentsMdSource {
    pub scope: AgentsMdScope,
    pub kind: AgentsMdKind,
    pub path: PathBuf,
    #[serde(default, skip_serializing, skip_deserializing)]
    pub content: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentsMdLoadStatus {
    Loaded,
    DuplicateOfAgentScope,
    NotFound,
    RootUnavailable,
    #[default]
    NotEvaluated,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct LoadedAgentsMd {
    #[serde(
        default,
        alias = "global_source",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_global_source: Option<AgentsMdSource>,
    #[serde(default)]
    pub user_global_status: AgentsMdLoadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_source: Option<AgentsMdSource>,
    #[serde(default)]
    pub agent_status: AgentsMdLoadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_source: Option<AgentsMdSource>,
    #[serde(default)]
    pub workspace_status: AgentsMdLoadStatus,
}

impl LoadedAgentsMd {
    pub fn total_chars(&self) -> usize {
        [
            self.user_global_source.as_ref(),
            self.agent_source.as_ref(),
            self.workspace_source.as_ref(),
        ]
        .into_iter()
        .flatten()
        .map(|source| source.content.chars().count())
        .sum()
    }

    /// Evaluate soft budget warning thresholds for all three AGENTS.md layers.
    /// Content is never silently truncated.
    pub fn budget_warnings(&self) -> Vec<AgentsMdBudgetWarning> {
        let mut warnings = Vec::new();
        let mut total_chars = 0usize;
        for source in [
            self.user_global_source.as_ref(),
            self.agent_source.as_ref(),
            self.workspace_source.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            let char_count = source.content.chars().count();
            total_chars = total_chars.saturating_add(char_count);
            if char_count > AGENTS_MD_FILE_SOFT_LIMIT_CHARS {
                let scope_label = match source.scope {
                    AgentsMdScope::UserGlobal => "user_global",
                    AgentsMdScope::Agent => "agent",
                    AgentsMdScope::Workspace => "workspace",
                };
                warnings.push(AgentsMdBudgetWarning {
                    kind: "file_soft_limit_exceeded".to_string(),
                    scope: Some(source.scope.clone()),
                    path: Some(source.path.clone()),
                    char_count,
                    threshold_chars: AGENTS_MD_FILE_SOFT_LIMIT_CHARS,
                    message: format!(
                        "AGENTS.md ({scope_label} at {}) has {char_count} chars, exceeding soft warning threshold of {AGENTS_MD_FILE_SOFT_LIMIT_CHARS} chars (full content preserved without truncation)",
                        source.path.display()
                    ),
                });
            }
        }
        if total_chars > AGENTS_MD_TOTAL_SOFT_LIMIT_CHARS {
            warnings.push(AgentsMdBudgetWarning {
                kind: "total_soft_limit_exceeded".to_string(),
                scope: None,
                path: None,
                char_count: total_chars,
                threshold_chars: AGENTS_MD_TOTAL_SOFT_LIMIT_CHARS,
                message: format!(
                    "Combined AGENTS.md layers total {total_chars} chars, exceeding soft warning threshold of {AGENTS_MD_TOTAL_SOFT_LIMIT_CHARS} chars (full content preserved without truncation)"
                ),
            });
        }
        warnings
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentsMdSourceView {
    pub scope: AgentsMdScope,
    pub kind: AgentsMdKind,
    pub path: PathBuf,
}

impl From<&AgentsMdSource> for AgentsMdSourceView {
    fn from(value: &AgentsMdSource) -> Self {
        Self {
            scope: value.scope.clone(),
            kind: value.kind.clone(),
            path: value.path.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct LoadedAgentsMdView {
    #[serde(
        default,
        alias = "global_source",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_global_source: Option<AgentsMdSourceView>,
    #[serde(default)]
    pub user_global_status: AgentsMdLoadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_source: Option<AgentsMdSourceView>,
    #[serde(default)]
    pub agent_status: AgentsMdLoadStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_source: Option<AgentsMdSourceView>,
    #[serde(default)]
    pub workspace_status: AgentsMdLoadStatus,
}

impl From<&LoadedAgentsMd> for LoadedAgentsMdView {
    fn from(value: &LoadedAgentsMd) -> Self {
        Self {
            user_global_source: value
                .user_global_source
                .as_ref()
                .map(AgentsMdSourceView::from),
            user_global_status: effective_agents_md_status(
                value.user_global_source.as_ref(),
                value.user_global_status,
            ),
            agent_source: value.agent_source.as_ref().map(AgentsMdSourceView::from),
            agent_status: effective_agents_md_status(
                value.agent_source.as_ref(),
                value.agent_status,
            ),
            workspace_source: value
                .workspace_source
                .as_ref()
                .map(AgentsMdSourceView::from),
            workspace_status: effective_agents_md_status(
                value.workspace_source.as_ref(),
                value.workspace_status,
            ),
        }
    }
}

fn effective_agents_md_status(
    source: Option<&AgentsMdSource>,
    status: AgentsMdLoadStatus,
) -> AgentsMdLoadStatus {
    if source.is_some() {
        AgentsMdLoadStatus::Loaded
    } else {
        status
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentMemorySource {
    pub path: PathBuf,
    #[serde(default, skip_serializing, skip_deserializing)]
    pub content: String,
    pub truncated: bool,
    pub total_chars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentMemorySourceView {
    pub path: PathBuf,
    pub truncated: bool,
    pub total_chars: usize,
}

impl From<&AgentMemorySource> for AgentMemorySourceView {
    fn from(value: &AgentMemorySource) -> Self {
        Self {
            path: value.path.clone(),
            truncated: value.truncated,
            total_chars: value.total_chars,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct LoadedAgentMemory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_source: Option<AgentMemorySource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_source: Option<AgentMemorySource>,
    #[serde(default)]
    pub budget_chars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct LoadedAgentMemoryView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_source: Option<AgentMemorySourceView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_source: Option<AgentMemorySourceView>,
    #[serde(default)]
    pub budget_chars: usize,
}

impl From<&LoadedAgentMemory> for LoadedAgentMemoryView {
    fn from(value: &LoadedAgentMemory) -> Self {
        Self {
            operator_source: value
                .operator_source
                .as_ref()
                .map(AgentMemorySourceView::from),
            self_source: value.self_source.as_ref().map(AgentMemorySourceView::from),
            budget_chars: value.budget_chars,
        }
    }
}
