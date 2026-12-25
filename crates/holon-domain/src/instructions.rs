use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::path::PathBuf;

/// Per-file character budget for a single AGENTS.md layer.
/// Workspace layers exceeding this budget are truncated on injection with an
/// inline notice; agent and user-global layers are preserved with a budget notice.
pub const AGENTS_MD_FILE_SOFT_LIMIT_CHARS: usize = 16_000;
/// Combined character budget across all three loaded AGENTS.md layers.
pub const AGENTS_MD_TOTAL_SOFT_LIMIT_CHARS: usize = 32_000;

/// Truncate instruction text to at most `max_chars` Unicode scalar values.
///
/// Prefers snapping back to a clean newline boundary when one appears in the
/// trailing half of the budget slice so Markdown rules are not split mid-line;
/// otherwise cuts cleanly at the exact UTF-8 character boundary.
pub fn truncate_agents_md_content(content: &str, max_chars: usize) -> (String, bool) {
    let total_chars = content.chars().count();
    if total_chars <= max_chars {
        return (content.to_string(), false);
    }
    if max_chars == 0 {
        return (String::new(), true);
    }
    let hard_end = content
        .char_indices()
        .nth(max_chars)
        .map(|(idx, _)| idx)
        .unwrap_or(content.len());
    let prefix = &content[..hard_end];
    let next_is_newline = content[hard_end..].starts_with('\n');
    let cut_end = if next_is_newline {
        hard_end
    } else if let Some(last_nl) = prefix.rfind('\n') {
        if last_nl >= hard_end / 2 {
            last_nl
        } else {
            hard_end
        }
    } else {
        hard_end
    };
    (content[..cut_end].to_string(), true)
}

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
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub total_chars: usize,
}

impl AgentsMdSource {
    pub fn loaded_chars(&self) -> usize {
        self.content.chars().count()
    }

    pub fn effective_total_chars(&self) -> usize {
        let loaded = self.loaded_chars();
        if self.total_chars == 0 && loaded > 0 {
            loaded
        } else {
            self.total_chars.max(loaded)
        }
    }

    /// Returns true when this source is the agent-home `AGENTS.md` file and
    /// its Unicode character count strictly exceeds the per-file soft limit.
    pub fn exceeds_agent_home_file_budget(&self) -> bool {
        self.scope == AgentsMdScope::Agent
            && self.effective_total_chars() > AGENTS_MD_FILE_SOFT_LIMIT_CHARS
    }

    /// Returns `(injected_content, loaded_chars, total_chars, truncated)`.
    /// Workspace sources are bounded by `AGENTS_MD_FILE_SOFT_LIMIT_CHARS`;
    /// agent and user-global sources are always preserved in full.
    pub fn effective_injection(&self) -> (Cow<'_, str>, usize, usize, bool) {
        let total_chars = self.effective_total_chars();
        if self.scope == AgentsMdScope::Workspace {
            if self.truncated {
                let loaded_chars = self.loaded_chars();
                return (
                    Cow::Borrowed(&self.content),
                    loaded_chars,
                    total_chars,
                    true,
                );
            }
            if self.loaded_chars() > AGENTS_MD_FILE_SOFT_LIMIT_CHARS {
                let (sliced, truncated) =
                    truncate_agents_md_content(&self.content, AGENTS_MD_FILE_SOFT_LIMIT_CHARS);
                let loaded_chars = sliced.chars().count();
                return (Cow::Owned(sliced), loaded_chars, total_chars, truncated);
            }
        }
        let loaded_chars = self.loaded_chars();
        (
            Cow::Borrowed(&self.content),
            loaded_chars,
            total_chars,
            self.truncated,
        )
    }

    pub fn truncate_to_budget(&mut self, max_chars: usize) {
        let total_chars = self.effective_total_chars();
        self.total_chars = total_chars;
        let (sliced, truncated) = truncate_agents_md_content(&self.content, max_chars);
        if truncated {
            self.content = sliced;
            self.truncated = true;
        }
    }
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
    /// Total injected characters across all three AGENTS.md layers (after
    /// applying workspace auto-load truncation where applicable).
    pub fn total_chars(&self) -> usize {
        [
            self.user_global_source.as_ref(),
            self.agent_source.as_ref(),
            self.workspace_source.as_ref(),
        ]
        .into_iter()
        .flatten()
        .map(|source| source.effective_injection().1)
        .sum()
    }

    /// Returns true when the agent-home `AGENTS.md` layer is loaded and
    /// strictly exceeds the per-file character soft limit.
    ///
    /// Other layers (`user_global`, `workspace`) and the combined multi-layer
    /// budget never trigger this check.
    pub fn agent_home_exceeds_file_budget(&self) -> bool {
        self.agent_source
            .as_ref()
            .is_some_and(AgentsMdSource::exceeds_agent_home_file_budget)
    }

    /// Evaluate budget warnings for all three AGENTS.md layers.
    /// Workspace layers over the per-file budget are truncated on injection;
    /// agent and user-global layers are preserved with a budget notice.
    pub fn budget_warnings(&self) -> Vec<AgentsMdBudgetWarning> {
        let mut warnings = Vec::new();
        let mut injected_total_chars = 0usize;
        for source in [
            self.user_global_source.as_ref(),
            self.agent_source.as_ref(),
            self.workspace_source.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            let (_, loaded_chars, total_chars, truncated) = source.effective_injection();
            injected_total_chars = injected_total_chars.saturating_add(loaded_chars);
            if truncated || total_chars > AGENTS_MD_FILE_SOFT_LIMIT_CHARS {
                let scope_label = match source.scope {
                    AgentsMdScope::UserGlobal => "user_global",
                    AgentsMdScope::Agent => "agent",
                    AgentsMdScope::Workspace => "workspace",
                };
                let message = if truncated {
                    format!(
                        "AGENTS.md ({scope_label} at {}) has {total_chars} chars, exceeding auto-load budget of {AGENTS_MD_FILE_SOFT_LIMIT_CHARS} chars (truncated to {loaded_chars} chars on injection)",
                        source.path.display()
                    )
                } else {
                    format!(
                        "AGENTS.md ({scope_label} at {}) has {total_chars} chars, exceeding soft warning threshold of {AGENTS_MD_FILE_SOFT_LIMIT_CHARS} chars (full content preserved without truncation)",
                        source.path.display()
                    )
                };
                warnings.push(AgentsMdBudgetWarning {
                    kind: "file_soft_limit_exceeded".to_string(),
                    scope: Some(source.scope.clone()),
                    path: Some(source.path.clone()),
                    char_count: total_chars,
                    threshold_chars: AGENTS_MD_FILE_SOFT_LIMIT_CHARS,
                    message,
                });
            }
        }
        if injected_total_chars > AGENTS_MD_TOTAL_SOFT_LIMIT_CHARS {
            warnings.push(AgentsMdBudgetWarning {
                kind: "total_soft_limit_exceeded".to_string(),
                scope: None,
                path: None,
                char_count: injected_total_chars,
                threshold_chars: AGENTS_MD_TOTAL_SOFT_LIMIT_CHARS,
                message: format!(
                    "Combined AGENTS.md layers total {injected_total_chars} chars, exceeding soft warning threshold of {AGENTS_MD_TOTAL_SOFT_LIMIT_CHARS} chars (full agent/user-global content preserved without truncation)"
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
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub total_chars: usize,
}

impl From<&AgentsMdSource> for AgentsMdSourceView {
    fn from(value: &AgentsMdSource) -> Self {
        let (_, _, total_chars, truncated) = value.effective_injection();
        Self {
            scope: value.scope.clone(),
            kind: value.kind.clone(),
            path: value.path.clone(),
            truncated,
            total_chars,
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
