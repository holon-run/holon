//! Deterministic topology diagnostics for supplied prompt profiles.

use std::path::PathBuf;

use holon_domain::{
    AgentIdentityView, ApplyPatchSurface, LoadedAgentMemory, LoadedAgentsMd, MessageEnvelope,
    SkillsRuntimeView, ToolSpec,
};
use serde_json::{json, Value};

use crate::{
    budget::estimate_text_tokens, fingerprint::shared_prefix_fingerprint, render_sections,
    shared_prefix_len, system_prompt::build_system_sections, tools::ToolPromptContext,
    PromptSection,
};

pub fn exact_tokens_or_zero(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        estimate_text_tokens(text)
    }
}

fn serialize_section_entry(section: &PromptSection) -> Value {
    let chars = section.content.chars().count();
    json!({
        "name": section.name,
        "id": section.id,
        "layout": section.layout,
        "stability": section.stability,
        "chars": chars,
        "estimated_tokens": exact_tokens_or_zero(&section.content),
    })
}

pub struct TopologyProfileSpec {
    pub profile: &'static str,
    pub identity: AgentIdentityView,
    pub message: MessageEnvelope,
    pub workspace_root: PathBuf,
    pub agents_md: LoadedAgentsMd,
    pub memory: LoadedAgentMemory,
    pub skills: SkillsRuntimeView,
    pub tools: Vec<ToolSpec>,
    pub apply_patch_surface: Option<ApplyPatchSurface>,
}

pub fn build_profile_entry(spec: TopologyProfileSpec) -> Value {
    let sections = build_system_sections(
        &spec.identity,
        &spec.message,
        &spec.workspace_root,
        &spec.agents_md,
        &spec.memory,
        &spec.skills,
        &spec.tools,
        ToolPromptContext {
            apply_patch_surface: spec.apply_patch_surface,
        },
    );
    let shared_count = shared_prefix_len(&sections);
    let rendered_shared = render_sections(&sections[..shared_count]);
    let rendered_system = render_sections(&sections);
    let tool_description_chars: usize = spec
        .tools
        .iter()
        .map(|tool| tool.description.chars().count())
        .sum();
    let tool_description_estimated_tokens: usize = spec
        .tools
        .iter()
        .map(|tool| exact_tokens_or_zero(&tool.description))
        .sum();

    json!({
        "profile": spec.profile,
        "apply_patch_surface": spec.apply_patch_surface.map(|surface| match surface {
            ApplyPatchSurface::UnifiedDiffJson => "unified_diff_json",
            ApplyPatchSurface::CodexDslFreeform => "codex_dsl_freeform",
        }),
        "tool_count": spec.tools.len(),
        "tool_names": spec.tools.iter().map(|tool| tool.name.clone()).collect::<Vec<_>>(),
        "tool_description_chars": tool_description_chars,
        "tool_description_estimated_tokens": tool_description_estimated_tokens,
        "shared_prefix_sections": shared_count,
        "shared_prefix_chars": rendered_shared.chars().count(),
        "shared_prefix_estimated_tokens": exact_tokens_or_zero(&rendered_shared),
        "shared_prefix_fingerprint": shared_prefix_fingerprint(&sections),
        "rendered_system_chars": rendered_system.chars().count(),
        "rendered_system_estimated_tokens": exact_tokens_or_zero(&rendered_system),
        "system_sections": sections.iter().map(serialize_section_entry).collect::<Vec<_>>(),
    })
}
