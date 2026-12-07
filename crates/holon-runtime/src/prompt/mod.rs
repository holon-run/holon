//! Prompt assembly module
//!
//! This module organizes prompt construction into clear layers:
//! - `tools`: Tool-specific prompt guidance (registry-style)
//! - Top-level: execution-oriented sections and overall assembly

mod resources;
pub mod tools;
mod topology_inventory;

pub use holon_context::effective_prompt::RenderedPrompt;
pub(crate) use holon_context::section;
pub use holon_context::{
    render_section, shared_prefix_len, time, PromptCacheIdentity, PromptCacheScopeDiagnostics,
    PromptLayout, PromptSection,
};
pub use resources::PromptResource;
pub use tools::{tool_sections, ToolPromptContext};
pub use topology_inventory::prompt_topology_inventory;

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::{
    context::{
        build_context, build_context_from_snapshot, reproject_recent_turns, BuiltContext,
        ContextConfig, ContextHistoryPreparation, ContextSnapshot, HistoryReprojection,
        RecentTurnsReprojection,
    },
    projection_eval::{HistorySelector, ProjectionOwner},
    storage::AppStorage,
    system::ExecutionSnapshot,
    tool::{ApplyPatchSurface, ToolSpec},
    types::{
        AgentIdentityView, AgentState, ContinuationResolution, LoadedAgentMemory, LoadedAgentsMd,
        MessageEnvelope, SkillsRuntimeView,
    },
};

pub use holon_domain::PromptStability;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error(
    "context build failed: configured_budget={configured_estimated_tokens}, effective_budget={effective_estimated_tokens}, runtime_time_reservation={runtime_time_reserved_tokens}"
)]
pub(crate) struct ContextBuildBudget {
    pub configured_estimated_tokens: usize,
    pub effective_estimated_tokens: usize,
    pub runtime_time_reserved_tokens: usize,
}

#[derive(Debug)]
pub struct EffectivePrompt {
    pub agent_home: PathBuf,
    pub identity: AgentIdentityView,
    pub execution: ExecutionSnapshot,
    pub rendered: RenderedPrompt,
    pub loaded_agents_md: PromptResource<LoadedAgentsMd>,
    pub loaded_agent_memory: PromptResource<LoadedAgentMemory>,
    pub(crate) recent_turns_reprojection: Option<RecentTurnsReprojection>,
    pub(crate) frozen_history_policy: ContextHistoryPreparation,
    pub(crate) frozen_projection_budget: Option<usize>,
    pub(crate) frozen_recent_message_limit: Option<usize>,
    pub(crate) _resource_read_material: Option<ResourcePromptMaterial>,
}

impl std::ops::Deref for EffectivePrompt {
    type Target = RenderedPrompt;

    fn deref(&self) -> &Self::Target {
        &self.rendered
    }
}

impl std::ops::DerefMut for EffectivePrompt {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.rendered
    }
}

impl Clone for EffectivePrompt {
    fn clone(&self) -> Self {
        let material = self._resource_read_material.clone();
        Self {
            rendered: self.rendered.clone(),
            agent_home: self.agent_home.clone(),
            identity: self.identity.clone(),
            execution: self.execution.clone(),
            loaded_agents_md: self.loaded_agents_md.clone(),
            loaded_agent_memory: self.loaded_agent_memory.clone(),
            recent_turns_reprojection: self.recent_turns_reprojection.clone(),
            frozen_history_policy: self.frozen_history_policy.clone(),
            frozen_projection_budget: self.frozen_projection_budget.clone(),
            frozen_recent_message_limit: self.frozen_recent_message_limit.clone(),
            _resource_read_material: material,
        }
    }
}

#[derive(Debug)]
pub(crate) struct ResourcePromptMaterial {
    pub(crate) observation:
        std::sync::Arc<crate::runtime::resource_observation::ResourceObservation>,
    pub(crate) allocation:
        Option<std::sync::Arc<crate::runtime::input_evidence_budget::BudgetViewGuard>>,
    pub(crate) model: Option<std::sync::Arc<crate::runtime::PreparedAgentModelState>>,
}
impl Clone for ResourcePromptMaterial {
    fn clone(&self) -> Self {
        Self {
            observation: self.observation.clone(),
            allocation: self.allocation.as_ref().map(|guard| guard.fork_owned()),
            model: self.model.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum HistoryReprojectionOutcome {
    Adopted {
        prompt: EffectivePrompt,
        turns_loaded: usize,
    },
    NoCurrentWorkItem,
    NoOwnedTurnRecords,
    IdenticalRenderNoop {
        prompt: EffectivePrompt,
        turns_loaded: usize,
    },
}

impl EffectivePrompt {
    pub(crate) fn with_media_tool_defaults(mut self, available_tools: &[ToolSpec]) -> Self {
        self.rendered
            .with_media_tool_defaults(&self.execution, available_tools);
        self
    }

    pub(crate) fn history_policy(&self) -> ContextHistoryPreparation {
        self.frozen_history_policy
    }

    pub(crate) fn frozen_projection_budget(&self) -> Option<usize> {
        self.frozen_projection_budget
    }

    pub(crate) fn frozen_recent_message_limit(&self) -> Option<usize> {
        self.frozen_recent_message_limit
    }

    /// Identity of the prepared history acquisition. Budget and selector rendering
    /// preserve it. This is not an owner publication revision.
    pub fn context_snapshot_id(&self) -> Option<u64> {
        self.recent_turns_reprojection
            .as_ref()
            .map(RecentTurnsReprojection::snapshot_id)
    }

    pub(crate) fn reproject_for_history_selector(
        &self,
        budget: usize,
        available_tools: &[ToolSpec],
        selector: HistorySelector,
        work_item_scoped_window: usize,
    ) -> Result<HistoryReprojectionOutcome> {
        if selector == HistorySelector::WorkItemScoped
            && !matches!(self.projection_owner, ProjectionOwner::WorkItem { .. })
        {
            return Ok(HistoryReprojectionOutcome::NoCurrentWorkItem);
        }
        let Some(reprojection) = self.recent_turns_reprojection.as_ref() else {
            return Ok(HistoryReprojectionOutcome::NoOwnedTurnRecords);
        };
        let (replacement, replacement_evidence, turns_loaded) = match reprojection
            .captured()
            .project(selector, budget, work_item_scoped_window)?
        {
            HistoryReprojection::NoCurrentWorkItem => {
                return Ok(HistoryReprojectionOutcome::NoCurrentWorkItem)
            }
            HistoryReprojection::NoOwnedTurnRecords => {
                return Ok(HistoryReprojectionOutcome::NoOwnedTurnRecords)
            }
            HistoryReprojection::Rendered {
                section,
                evidence,
                turns_loaded,
            } => (section, evidence, turns_loaded),
        };
        let selected = match selector {
            HistorySelector::RecentTurns => reprojection.select_recent(),
            HistorySelector::WorkItemScoped => {
                reprojection.select_scoped(work_item_scoped_window)?
            }
        };
        let update = self.rendered.prepare_recent_turns_update(Some(replacement));
        let mut prompt = self.clone();
        prompt.recent_turns_reprojection = Some(selected);
        if !prompt.rendered.apply_recent_turns_update(
            update,
            Some(replacement_evidence),
            &prompt.execution,
            available_tools,
        ) {
            return Ok(HistoryReprojectionOutcome::IdenticalRenderNoop {
                prompt,
                turns_loaded,
            });
        }
        Ok(HistoryReprojectionOutcome::Adopted {
            prompt,
            turns_loaded,
        })
    }

    pub(crate) fn recent_turns_initial_budget(&self) -> Option<usize> {
        self.recent_turns_reprojection
            .as_ref()
            .map(RecentTurnsReprojection::initial_budget)
    }

    pub(crate) fn recent_turn_count(&self) -> usize {
        self.recent_turns_reprojection
            .as_ref()
            .map_or(0, RecentTurnsReprojection::turn_count)
    }

    pub(crate) fn reproject_recent_turns(
        &self,
        budget: usize,
        available_tools: &[ToolSpec],
    ) -> Option<Self> {
        let reprojection = self.recent_turns_reprojection.as_ref()?;
        if budget >= reprojection.initial_budget() {
            return None;
        }
        let replacement = reproject_recent_turns(reprojection, budget);
        let update = self.rendered.prepare_recent_turns_update(replacement);
        if !update.changed(&self.rendered) {
            return None;
        }
        let mut prompt = self.clone();
        prompt.recent_turns_reprojection = Some(reprojection.with_initial_budget(budget));
        prompt
            .rendered
            .apply_recent_turns_update(update, None, &prompt.execution, available_tools);
        Some(prompt)
    }

    pub fn render_dump(&self) -> String {
        self.rendered.render_dump(
            &self.agent_home,
            &self.identity,
            &self.execution,
            &self.loaded_agents_md,
        )
    }
}

pub fn build_effective_prompt(
    storage: &AppStorage,
    session: &AgentState,
    execution: &ExecutionSnapshot,
    current_message: &MessageEnvelope,
    config: &ContextConfig,
    workspace_root: &Path,
    agent_home: &Path,
    identity: &AgentIdentityView,
    loaded_agents_md: LoadedAgentsMd,
    loaded_agent_memory: LoadedAgentMemory,
    skills: &SkillsRuntimeView,
    available_tools: &[ToolSpec],
    continuation: Option<&ContinuationResolution>,
) -> Result<EffectivePrompt> {
    build_effective_prompt_with_tool_prompt_context(
        storage,
        session,
        execution,
        current_message,
        config,
        workspace_root,
        agent_home,
        identity,
        loaded_agents_md,
        loaded_agent_memory,
        skills,
        available_tools,
        ToolPromptContext::default(),
        None,
        continuation,
    )
}

pub fn build_effective_prompt_with_apply_patch_surface(
    storage: &AppStorage,
    session: &AgentState,
    execution: &ExecutionSnapshot,
    current_message: &MessageEnvelope,
    config: &ContextConfig,
    workspace_root: &Path,
    agent_home: &Path,
    identity: &AgentIdentityView,
    loaded_agents_md: LoadedAgentsMd,
    loaded_agent_memory: LoadedAgentMemory,
    skills: &SkillsRuntimeView,
    available_tools: &[ToolSpec],
    apply_patch_surface: ApplyPatchSurface,
    continuation: Option<&ContinuationResolution>,
) -> Result<EffectivePrompt> {
    build_effective_prompt_with_tool_prompt_context(
        storage,
        session,
        execution,
        current_message,
        config,
        workspace_root,
        agent_home,
        identity,
        loaded_agents_md,
        loaded_agent_memory,
        skills,
        available_tools,
        ToolPromptContext {
            apply_patch_surface: Some(apply_patch_surface),
        },
        None,
        continuation,
    )
}

pub(crate) fn build_effective_prompt_with_tool_prompt_context(
    storage: &AppStorage,
    session: &AgentState,
    execution: &ExecutionSnapshot,
    current_message: &MessageEnvelope,
    config: &ContextConfig,
    workspace_root: &Path,
    agent_home: &Path,
    identity: &AgentIdentityView,
    loaded_agents_md: LoadedAgentsMd,
    loaded_agent_memory: LoadedAgentMemory,
    skills: &SkillsRuntimeView,
    available_tools: &[ToolSpec],
    tool_prompt_context: ToolPromptContext,
    mcp_usage: Option<String>,
    continuation: Option<&ContinuationResolution>,
) -> Result<EffectivePrompt> {
    let mut time_reserved_config = config.clone();
    time_reserved_config.prompt_budget_estimated_tokens = config
        .prompt_budget_estimated_tokens
        .checked_sub(time::RUNTIME_TIME_RESERVED_TOKENS)
        .ok_or_else(|| anyhow::anyhow!("context budget cannot reserve runtime time"))?;
    let built_context = build_context(
        storage,
        session,
        execution,
        skills,
        current_message,
        continuation,
        &time_reserved_config,
        agent_home,
    )
    .map_err(|error| {
        if error.is::<crate::context::ContextPlanningError>() {
            error.context(ContextBuildBudget {
                configured_estimated_tokens: config.prompt_budget_estimated_tokens,
                effective_estimated_tokens: time_reserved_config.prompt_budget_estimated_tokens,
                runtime_time_reserved_tokens: time::RUNTIME_TIME_RESERVED_TOKENS,
            })
        } else {
            error
        }
    })?;
    assemble_effective_prompt(
        built_context,
        session,
        execution,
        current_message,
        workspace_root,
        agent_home,
        identity,
        loaded_agents_md,
        loaded_agent_memory,
        skills,
        available_tools,
        tool_prompt_context,
        mcp_usage,
    )
}

/// Pure prompt construction over a fully prepared context. The acquisition
/// config has already reserved runtime-time tokens before its SQLite view opens.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_effective_prompt_from_context_snapshot(
    snapshot: &ContextSnapshot,
    workspace_root: &Path,
    agent_home: &Path,
    identity: &AgentIdentityView,
    loaded_agents_md: impl Into<PromptResource<LoadedAgentsMd>>,
    loaded_agent_memory: impl Into<PromptResource<LoadedAgentMemory>>,
    available_tools: &[ToolSpec],
    tool_prompt_context: ToolPromptContext,
    mcp_usage: Option<String>,
) -> Result<EffectivePrompt> {
    let effective_estimated_tokens = snapshot.prepared_budget();
    let built_context =
        build_context_from_snapshot(snapshot, effective_estimated_tokens).map_err(|error| {
            if error.is::<crate::context::ContextPlanningError>() {
                error.context(ContextBuildBudget {
                    configured_estimated_tokens: effective_estimated_tokens
                        + time::RUNTIME_TIME_RESERVED_TOKENS,
                    effective_estimated_tokens,
                    runtime_time_reserved_tokens: time::RUNTIME_TIME_RESERVED_TOKENS,
                })
            } else {
                error
            }
        })?;
    let mut prompt = assemble_effective_prompt(
        built_context,
        snapshot.agent(),
        snapshot.execution(),
        snapshot.current_message(),
        workspace_root,
        agent_home,
        identity,
        loaded_agents_md,
        loaded_agent_memory,
        snapshot.skills(),
        available_tools,
        tool_prompt_context,
        mcp_usage,
    )?;
    prompt._resource_read_material =
        snapshot
            .resident_resources()
            .map(|observation| ResourcePromptMaterial {
                observation: observation.clone(),
                allocation: snapshot.resource_allocation().cloned(),
                model: None,
            });
    Ok(prompt)
}

#[allow(clippy::too_many_arguments)]
fn assemble_effective_prompt(
    built_context: BuiltContext,
    session: &AgentState,
    execution: &ExecutionSnapshot,
    current_message: &MessageEnvelope,
    workspace_root: &Path,
    agent_home: &Path,
    identity: &AgentIdentityView,
    loaded_agents_md: impl Into<PromptResource<LoadedAgentsMd>>,
    loaded_agent_memory: impl Into<PromptResource<LoadedAgentMemory>>,
    skills: &SkillsRuntimeView,
    available_tools: &[ToolSpec],
    tool_prompt_context: ToolPromptContext,
    mcp_usage: Option<String>,
) -> Result<EffectivePrompt> {
    let loaded_agents_md = loaded_agents_md.into();
    let loaded_agent_memory = loaded_agent_memory.into();
    let rendered = RenderedPrompt::assemble(
        session,
        execution,
        current_message,
        workspace_root,
        identity,
        &loaded_agents_md,
        &loaded_agent_memory,
        skills,
        available_tools,
        tool_prompt_context,
        mcp_usage,
        built_context.sections,
        built_context.projection_evidence,
        built_context.plan_evidence,
    );

    Ok(EffectivePrompt {
        agent_home: agent_home.to_path_buf(),
        identity: identity.clone(),
        execution: execution.clone(),
        loaded_agents_md,
        loaded_agent_memory,
        rendered,
        recent_turns_reprojection: built_context.recent_turns_reprojection,
        frozen_history_policy: built_context.history_policy,
        frozen_projection_budget: Some(built_context.projection_budget),
        frozen_recent_message_limit: Some(built_context.recent_message_limit),
        _resource_read_material: None,
    })
}

pub fn context_sections_from_built_context(built: BuiltContext) -> Vec<PromptSection> {
    built.sections
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests {
    use crate::types::{
        AgentIdentityView, AgentKind, AgentOwnership, AgentProfilePreset, AgentRegistryStatus,
        AgentVisibility, AgentsMdKind, AgentsMdSource, AuthorityClass, MessageBody, MessageKind,
        MessageOrigin, Priority,
    };

    use super::*;
    use holon_context::{render_sections, system_prompt::build_system_sections};

    fn sample_message() -> MessageEnvelope {
        MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "hello".into(),
            },
        )
    }

    fn sample_identity() -> AgentIdentityView {
        AgentIdentityView {
            agent_id: "default".into(),
            name: None,
            kind: AgentKind::Default,
            visibility: AgentVisibility::Public,
            ownership: AgentOwnership::SelfOwned,
            profile_preset: AgentProfilePreset::PublicNamed,
            can_rename: false,
            status: AgentRegistryStatus::Active,
            is_default_agent: true,
            incarnation: 1,
            parent_agent_id: None,
            lineage_parent_agent_id: None,
            delegated_from_task_id: None,
        }
    }

    #[test]
    fn real_loader_guidance_is_injected_once_only_for_same_file() {
        let agent = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let marker = "unique-agent-workspace-guidance-3889";
        for root in [agent.path(), workspace.path()] {
            std::fs::write(root.join("AGENTS.md"), marker).unwrap();
        }

        for (root, expected_count) in [(agent.path(), 1), (workspace.path(), 2)] {
            let loaded = crate::agents_md::load_agents_md(None, agent.path(), Some(root)).unwrap();
            let sections = build_system_sections(
                &sample_identity(),
                &sample_message(),
                agent.path(),
                &loaded,
                &LoadedAgentMemory::default(),
                &SkillsRuntimeView::default(),
                &[],
                ToolPromptContext::default(),
            );
            let system = render_sections(&sections);
            assert_eq!(system.matches(marker).count(), expected_count);
            assert!(sections
                .iter()
                .any(|section| section.name == "agent_agents_md"));
            assert_eq!(
                sections
                    .iter()
                    .any(|section| section.name == "workspace_agents_md"),
                expected_count == 2
            );
            if expected_count == 1 {
                assert_eq!(
                    holon_context::system_prompt::describe_agents_md_source(
                        None,
                        loaded.workspace_status,
                    ),
                    "duplicate of agent scope (guidance included there)"
                );
            }
        }
    }
}
