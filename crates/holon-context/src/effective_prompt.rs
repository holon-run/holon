//! Rendered prompt data and projections over already captured inputs.

use std::path::Path;

use holon_domain::{
    execution_types::ExecutionSnapshot, AgentIdentityView, AgentState, LoadedAgentMemory,
    LoadedAgentsMd, MessageEnvelope, SkillsRuntimeView, ToolSpec,
};
use holon_provider::token_estimate::estimate_text_tokens;
use holon_system::execution_policy_summary_lines;

use crate::{
    fingerprint::{
        prompt_cache_key, prompt_cache_scope_diagnostics, prompt_cache_scope_fingerprint,
        prompt_cache_scope_fingerprint_for_agent, prompt_context_fingerprint,
        reprojected_context_fingerprint, shared_prefix_fingerprint,
    },
    planner::ContextPlanEvidence,
    projection_eval::{
        compare_history_selectors, legacy_manifest_from_input, manifest_from_input,
        HistorySelector, ProjectionBindingSummary, ProjectionEvidenceIndex, ProjectionEvidenceRef,
        ProjectionManifest, ProjectionManifestInput, ProjectionOwner, ProjectionScorecard,
    },
    render_sections, section, shared_prefix_len,
    system_prompt::{build_system_sections, describe_agents_md_source},
    tools::ToolPromptContext,
    PromptCacheIdentity, PromptCacheScopeDiagnostics, PromptSection, PromptStability,
};

#[derive(Debug, Clone)]
pub struct RenderedPrompt {
    pub cache_identity: PromptCacheIdentity,
    pub system_sections: Vec<PromptSection>,
    pub context_sections: Vec<PromptSection>,
    pub rendered_system_prompt: String,
    pub rendered_context_attachment: String,
    pub projection_owner: ProjectionOwner,
    pub projection_binding: Option<ProjectionBindingSummary>,
    pub projection_turn_id: Option<String>,
    pub projection_evidence: ProjectionEvidenceIndex,
    pub context_plan_evidence: ContextPlanEvidence,
}

pub struct RecentTurnsUpdate {
    sections: Vec<PromptSection>,
    rendered: String,
    replacement_index: Option<usize>,
}

impl RecentTurnsUpdate {
    pub fn changed(&self, prompt: &RenderedPrompt) -> bool {
        self.rendered != prompt.rendered_context_attachment
    }
}

impl RenderedPrompt {
    #[allow(clippy::too_many_arguments)]
    pub fn assemble(
        session: &AgentState,
        execution: &ExecutionSnapshot,
        current_message: &MessageEnvelope,
        workspace_root: &Path,
        identity: &AgentIdentityView,
        loaded_agents_md: &LoadedAgentsMd,
        loaded_agent_memory: &LoadedAgentMemory,
        skills: &SkillsRuntimeView,
        available_tools: &[ToolSpec],
        tool_prompt_context: ToolPromptContext,
        mcp_usage: Option<String>,
        context_sections: Vec<PromptSection>,
        projection_evidence: ProjectionEvidenceIndex,
        context_plan_evidence: ContextPlanEvidence,
    ) -> Self {
        let mut system_sections = build_system_sections(
            identity,
            current_message,
            workspace_root,
            loaded_agents_md,
            loaded_agent_memory,
            skills,
            available_tools,
            tool_prompt_context,
        );
        if let Some(content) = mcp_usage {
            let footer = system_sections
                .iter()
                .position(|section| section.name == "response_language")
                .unwrap_or(system_sections.len());
            system_sections.insert(
                footer,
                crate::system_prompt::connector_usage_contract_section(content),
            );
        }
        debug_assert!(
            crate::is_stability_monotonic(&system_sections, &context_sections),
            "{:?}",
            crate::first_stability_monotonicity_violation(&system_sections, &context_sections)
                .map(|(turn_sec, non_turn)| format!(
                    "prompt stability monotonicity violated: non-TurnScoped `{}` ({:?}) after TurnScoped `{}`",
                    non_turn.id, non_turn.stability, turn_sec.id
                ))
        );
        let rendered_system_prompt = render_sections(&system_sections);
        let rendered_context_attachment = render_sections(&context_sections);
        let context_fingerprint = prompt_context_fingerprint(
            session,
            execution,
            &system_sections,
            &context_sections,
            available_tools,
        );
        let cache_scope_fingerprint = prompt_cache_scope_fingerprint(
            session,
            execution,
            &system_sections,
            &context_sections,
            available_tools,
        );

        Self {
            cache_identity: PromptCacheIdentity {
                agent_id: session.id.clone(),
                prompt_cache_key: prompt_cache_key(&session.id, &cache_scope_fingerprint),
                context_fingerprint,
                compression_epoch: session.working_memory.compression_epoch,
            },
            system_sections,
            context_sections,
            rendered_system_prompt,
            rendered_context_attachment,
            projection_owner: built_context_owner(session),
            projection_binding: session.current_execution_binding.as_ref().map(|binding| {
                ProjectionBindingSummary {
                    source_message_id: binding.source_message_id.clone(),
                    turn_id: binding.turn_id.clone(),
                    owner: binding.owner.as_ref().map(ProjectionOwner::from),
                    work_item_id: binding.work_item_id.clone(),
                    claimed_work_revision: binding.claimed_work_revision,
                }
            }),
            projection_turn_id: current_message.turn_id.clone(),
            projection_evidence: projection_evidence,
            context_plan_evidence: context_plan_evidence,
        }
    }

    pub fn with_media_tool_defaults(
        &mut self,
        execution: &ExecutionSnapshot,
        available_tools: &[ToolSpec],
    ) {
        let view = available_tools
            .iter()
            .any(|tool| tool.name == holon_tools::names::VIEW_IMAGE);
        let generate = available_tools
            .iter()
            .any(|tool| tool.name == holon_tools::names::GENERATE_IMAGE);
        if !view && !generate {
            return;
        }
        let mut lines = vec![
            "Media model overrides are optional and single-call only; omission preserves configured/default routing. Exact overrides do not silently fall back; rejected overrides report callable route candidates in tool error details.".to_string(),
        ];
        // Route identifiers and live availability stay in tool results/error hints so
        // transient route-health shifts never churn the system prompt or cache key.
        if generate {
            lines.push(
                "GenerateImage final output_format defaults to PNG; omit size/background/aspect_ratio/resolution to use route-specific defaults unless the selected model's generation contract is known.".to_string(),
            );
        }
        self.system_sections
            .retain(|section| section.name != "media_tool_defaults");
        let footer = self
            .system_sections
            .iter()
            .position(|section| section.name == "response_language")
            .unwrap_or(self.system_sections.len());
        self.system_sections.insert(
            footer,
            section(
                "media_tool_defaults",
                PromptStability::AgentScoped,
                lines.join("\n"),
            ),
        );
        debug_assert!(
            crate::is_stability_monotonic(&self.system_sections, &self.context_sections),
            "{:?}",
            crate::first_stability_monotonicity_violation(
                &self.system_sections,
                &self.context_sections,
            )
            .map(|(turn_sec, non_turn)| format!(
                "prompt stability monotonicity violated: non-TurnScoped `{}` ({:?}) after TurnScoped `{}`",
                non_turn.id, non_turn.stability, turn_sec.id
            ))
        );
        self.rendered_system_prompt = render_sections(&self.system_sections);
        let scope = prompt_cache_scope_fingerprint_for_agent(
            &self.cache_identity.agent_id,
            execution,
            &self.system_sections,
            &self.context_sections,
            available_tools,
        );
        self.cache_identity.prompt_cache_key =
            prompt_cache_key(&self.cache_identity.agent_id, &scope);
        self.cache_identity.context_fingerprint = reprojected_context_fingerprint(
            &self.cache_identity,
            execution,
            &self.system_sections,
            &self.context_sections,
            available_tools,
        );
    }

    pub fn history_reprojection_budget(&self, maximum: usize) -> usize {
        let recent_turns_allocated = self
            .context_plan_evidence
            .decisions
            .iter()
            .find(|decision| decision.candidate_id == "recent_turns")
            .map_or(0, |decision| decision.allocated_estimated_tokens);
        let other_allocated = self
            .context_plan_evidence
            .allocated_estimated_tokens
            .saturating_sub(recent_turns_allocated);
        self.context_plan_evidence
            .total_budget_estimated_tokens
            .saturating_sub(other_allocated)
            .min(maximum)
    }

    pub fn prepare_recent_turns_update(
        &self,
        replacement: Option<PromptSection>,
    ) -> RecentTurnsUpdate {
        let mut sections = self
            .context_sections
            .iter()
            .filter(|section| section.name != "recent_turns")
            .cloned()
            .collect::<Vec<_>>();
        let mut replacement_index = None;
        if let Some(replacement) = replacement {
            let index = self
                .context_sections
                .iter()
                .position(|section| section.name == "recent_turns")
                .unwrap_or(sections.len())
                .min(sections.len());
            sections.insert(index, replacement);
            replacement_index = Some(index);
        }
        let rendered = render_sections(&sections);
        RecentTurnsUpdate {
            sections,
            rendered,
            replacement_index,
        }
    }

    pub fn apply_recent_turns_update(
        &mut self,
        update: RecentTurnsUpdate,
        evidence: Option<Vec<ProjectionEvidenceRef>>,
        execution: &ExecutionSnapshot,
        available_tools: &[ToolSpec],
    ) -> bool {
        if let Some(evidence) = evidence {
            self.projection_evidence
                .insert("recent_turns".to_string(), evidence);
        }
        self.context_plan_evidence.record_reprojection(
            "recent_turns",
            update
                .replacement_index
                .map(|index| &update.sections[index]),
        );
        if !update.changed(self) {
            return false;
        }
        self.cache_identity.context_fingerprint = reprojected_context_fingerprint(
            &self.cache_identity,
            execution,
            &self.system_sections,
            &update.sections,
            available_tools,
        );
        self.context_sections = update.sections;
        self.rendered_context_attachment = update.rendered;
        true
    }

    fn manifest_input(&self) -> ProjectionManifestInput<'_> {
        ProjectionManifestInput {
            system_sections: &self.system_sections,
            context_sections: &self.context_sections,
            owner: &self.projection_owner,
            binding: self.projection_binding.as_ref(),
            turn_id: self.projection_turn_id.as_deref(),
            evidence: &self.projection_evidence,
            plan_evidence: &self.context_plan_evidence,
        }
    }

    pub fn projection_manifest(&self) -> ProjectionManifest {
        legacy_manifest_from_input(self.manifest_input(), estimate_text_tokens)
    }

    pub fn projection_manifest_for_selector(
        &self,
        selector: HistorySelector,
    ) -> ProjectionManifest {
        manifest_from_input(self.manifest_input(), selector, estimate_text_tokens)
    }

    pub fn compare_history_selectors(&self) -> serde_json::Result<ProjectionScorecard> {
        compare_history_selectors(
            &self.projection_manifest_for_selector(HistorySelector::RecentTurns),
            &self.projection_manifest_for_selector(HistorySelector::WorkItemScoped),
        )
    }

    pub fn cache_scope_diagnostics(&self) -> PromptCacheScopeDiagnostics {
        prompt_cache_scope_diagnostics(&self.system_sections, &self.context_sections)
    }

    pub fn render_dump(
        &self,
        agent_home: &Path,
        identity: &AgentIdentityView,
        execution: &ExecutionSnapshot,
        loaded_agents_md: &LoadedAgentsMd,
    ) -> String {
        let mut output = Vec::new();
        let cache_diagnostics = self.cache_scope_diagnostics();

        output.push("## Prompt Topology".to_string());
        output.push("".to_string());
        output.push("Section inventory:".to_string());
        append_section_inventory(&mut output, "system", &self.system_sections);
        append_section_inventory(&mut output, "context", &self.context_sections);
        let shared_sections = shared_prefix_len(&self.system_sections);
        output.push(format!(
            "Shared system prefix: sections={}, chars={}, fingerprint={}",
            shared_sections,
            render_sections(&self.system_sections[..shared_sections])
                .chars()
                .count(),
            shared_prefix_fingerprint(&self.system_sections)
        ));
        output.push(format!(
            "Rendered system chars: {}",
            self.rendered_system_prompt.chars().count()
        ));
        output.push(format!(
            "Rendered context chars: {}",
            self.rendered_context_attachment.chars().count()
        ));
        output.push("".to_string());
        output.push("## Execution State".to_string());
        output.push("".to_string());
        output.push(format!("Agent home: {}", agent_home.display()));
        output.push(format!("Agent id: {}", identity.agent_id));
        output.push(format!("Identity status: {:?}", identity.status));
        output.push(format!(
            "Identity relation: {}",
            identity.relation_summary()
        ));
        output.push(format!(
            "Prompt cache key: {}",
            self.cache_identity.prompt_cache_key
        ));
        output.push(format!(
            "Context fingerprint: {}",
            self.cache_identity.context_fingerprint
        ));
        output.push(format!(
            "Compression epoch: {}",
            self.cache_identity.compression_epoch
        ));
        output.push(format!(
            "Cacheable sections: system={}, context={}",
            cache_diagnostics.cacheable_system_sections,
            cache_diagnostics.cacheable_context_sections
        ));
        output.push(format!(
            "Turn-scoped sections: system={}, context={}",
            cache_diagnostics.turn_scoped_system_sections,
            cache_diagnostics.turn_scoped_context_sections
        ));
        output.push(format!(
            "Cacheable chars: system={}, context={}",
            cache_diagnostics.cacheable_system_chars, cache_diagnostics.cacheable_context_chars
        ));
        output.push(format!(
            "Turn-scoped chars: system={}, context={}",
            cache_diagnostics.turn_scoped_system_chars, cache_diagnostics.turn_scoped_context_chars
        ));
        output.push(format!(
            "Cacheable system fingerprint: {}",
            cache_diagnostics.cacheable_system_fingerprint
        ));
        output.push(format!(
            "Cacheable context fingerprint: {}",
            cache_diagnostics.cacheable_context_fingerprint
        ));
        output.push(format!(
            "Turn-scoped fingerprint: {}",
            cache_diagnostics.turn_scoped_fingerprint
        ));
        output.extend(execution_policy_summary_lines(execution));
        output.push(format!(
            "User-global AGENTS.md: {}",
            describe_agents_md_source(
                loaded_agents_md.user_global_source.as_ref(),
                loaded_agents_md.user_global_status,
            )
        ));
        output.push(format!(
            "Agent AGENTS.md: {}",
            describe_agents_md_source(
                loaded_agents_md.agent_source.as_ref(),
                loaded_agents_md.agent_status,
            )
        ));
        output.push(format!(
            "Workspace AGENTS.md: {}",
            describe_agents_md_source(
                loaded_agents_md.workspace_source.as_ref(),
                loaded_agents_md.workspace_status,
            )
        ));
        output.push("".to_string());
        output.push("System sections:".to_string());
        for (index, section) in self.system_sections.iter().enumerate() {
            output.push(format!(
                "  - #{} [{}] (id: {}, stability: {:?}, cache scope: {}, chars: {})",
                index + 1,
                section.name,
                section.id,
                section.stability,
                prompt_cache_scope_label(section.stability),
                section.content.chars().count()
            ));
        }
        output.push("".to_string());
        output.push("Context sections:".to_string());
        for (index, section) in self.context_sections.iter().enumerate() {
            output.push(format!(
                "  - #{} [{}] (id: {}, stability: {:?}, cache scope: {}, chars: {})",
                index + 1,
                section.name,
                section.id,
                section.stability,
                prompt_cache_scope_label(section.stability),
                section.content.chars().count()
            ));
        }
        output.push("".to_string());
        output.push("Context budget plan:".to_string());
        output.push(format!(
            "  - total estimated tokens: {}",
            self.context_plan_evidence.total_budget_estimated_tokens
        ));
        output.push(format!(
            "  - allocated estimated tokens: {}",
            self.context_plan_evidence.allocated_estimated_tokens
        ));
        for decision in &self.context_plan_evidence.decisions {
            output.push(format!(
                "  - [{}] section={} outcome={} reason={} requested={} minimum={} allocated={}",
                decision.candidate_id,
                decision.section_name,
                decision.outcome.label(),
                decision.reason.code(),
                decision.requested_estimated_tokens,
                decision.minimum_estimated_tokens,
                decision.allocated_estimated_tokens,
            ));
        }
        output.push("".to_string());
        output.push("## Rendered Prompt Content".to_string());
        output.push("".to_string());

        output.push("== System Sections ==".to_string());
        for section in &self.system_sections {
            output.push(format!(
                "[{}][id: {}][{:?}][{:?}]\n{}",
                section.name, section.id, section.stability, section.layout, section.content
            ));
        }
        output.push("== Context Sections ==".to_string());
        for section in &self.context_sections {
            output.push(format!(
                "[{}][id: {}][{:?}][{:?}]\n{}",
                section.name, section.id, section.stability, section.layout, section.content
            ));
        }
        output.push("== Rendered System Prompt ==".to_string());
        output.push(self.rendered_system_prompt.clone());
        output.push("== Rendered Context Attachment ==".to_string());
        output.push(self.rendered_context_attachment.clone());
        output.join("\n\n")
    }
}

fn append_section_inventory(output: &mut Vec<String>, label: &str, sections: &[PromptSection]) {
    output.push(format!(
        "  - {}: total={}, stable={}, agent_scoped={}, turn_scoped={}",
        label,
        sections.len(),
        count_sections_by_stability(sections, PromptStability::Stable),
        count_sections_by_stability(sections, PromptStability::AgentScoped),
        count_sections_by_stability(sections, PromptStability::TurnScoped)
    ));
}

fn count_sections_by_stability(sections: &[PromptSection], stability: PromptStability) -> usize {
    sections
        .iter()
        .filter(|section| section.stability == stability)
        .count()
}

fn prompt_cache_scope_label(stability: PromptStability) -> &'static str {
    match stability {
        PromptStability::Stable | PromptStability::AgentScoped => "included",
        PromptStability::TurnScoped => "turn-only",
    }
}

fn built_context_owner(session: &AgentState) -> ProjectionOwner {
    session
        .current_execution_binding
        .as_ref()
        .and_then(|binding| binding.owner.as_ref())
        .map(ProjectionOwner::from)
        .or_else(|| {
            session
                .current_execution_binding
                .as_ref()
                .and_then(|binding| binding.work_item_id.as_ref())
                .map(|work_item_id| ProjectionOwner::WorkItem {
                    work_item_id: work_item_id.clone(),
                })
        })
        .unwrap_or_else(|| ProjectionOwner::LegacyUnbound {
            agent_id: session.id.clone(),
        })
}

#[cfg(test)]
mod stability_layering_tests;
#[cfg(test)]
mod tests;
