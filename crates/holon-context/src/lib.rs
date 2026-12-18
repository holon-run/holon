//! Context budget planning and prompt rendering over captured inputs.

pub use holon_domain::PromptStability;
use serde::{Deserialize, Serialize};

pub mod assembly;
pub mod budget;
pub mod checkpoint_prompts;
pub mod context_management;
pub mod docs;
pub mod effective_prompt;
pub mod episodes;
pub mod fingerprint;
pub mod history;
pub mod history_reprojection;
pub mod planner;
pub mod projection_eval;
pub mod prompt_topology;
pub mod provider_request;
pub mod records;
pub mod render;
pub mod system_prompt;
pub mod time;
pub mod tools;
pub mod turn_local_projection;

/// Physical prompt placement, independent of a section's cache invalidation scope.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PromptLayout {
    SharedPrefix,
    #[default]
    ScopedSuffix,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptSection {
    pub name: String,
    pub id: String,
    pub content: String,
    pub stability: PromptStability,
    #[serde(default)]
    pub layout: PromptLayout,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptCacheIdentity {
    pub agent_id: String,
    pub prompt_cache_key: String,
    pub context_fingerprint: String,
    pub compression_epoch: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptCacheScopeDiagnostics {
    pub cacheable_system_sections: usize,
    pub cacheable_context_sections: usize,
    pub turn_scoped_system_sections: usize,
    pub turn_scoped_context_sections: usize,
    pub cacheable_system_chars: usize,
    pub cacheable_context_chars: usize,
    pub turn_scoped_system_chars: usize,
    pub turn_scoped_context_chars: usize,
    pub cacheable_system_fingerprint: String,
    pub cacheable_context_fingerprint: String,
    pub turn_scoped_fingerprint: String,
}

pub fn render_sections(sections: &[PromptSection]) -> String {
    render_section_blocks(sections).concat()
}

/// Render canonical blocks, including each block's following separator.
/// A shared-only prompt keeps its final separator so adding scoped sections
/// cannot change any shared-prefix block's bytes.
pub fn render_section_blocks(sections: &[PromptSection]) -> Vec<String> {
    let shared_end = shared_prefix_len(sections);
    sections
        .iter()
        .enumerate()
        .map(|(index, section)| {
            let mut block = render_section(section);
            if index + 1 < sections.len() || index < shared_end {
                block.push_str("\n\n");
            }
            block
        })
        .collect()
}

pub fn render_section(section: &PromptSection) -> String {
    format!("## {}\n{}", section.name, section.content)
}

/// Count only the contiguous, explicitly audited shared prefix.
/// Later shared labels cannot extend the boundary across scoped content.
pub fn shared_prefix_len(sections: &[PromptSection]) -> usize {
    sections
        .iter()
        .take_while(|section| section.layout == PromptLayout::SharedPrefix)
        .count()
}

/// Returns the first non-`TurnScoped` section that appears after a `TurnScoped`
/// section across `system_sections` followed by `context_sections`.
///
/// This enforces cacheability monotonicity: a contiguous cacheable prefix
/// (`Stable` / `AgentScoped`) followed by a contiguous `TurnScoped` suffix.
/// Within `system_sections`, `response_language` intentionally stays as the
/// fixed `Stable` footer after `AgentScoped` guidance per
/// `docs/rfcs/shared-system-prompt-prefix.md`.
pub fn first_stability_monotonicity_violation<'a>(
    system_sections: &'a [PromptSection],
    context_sections: &'a [PromptSection],
) -> Option<(&'a PromptSection, &'a PromptSection)> {
    let mut first_turn_scoped: Option<&'a PromptSection> = None;
    for section in system_sections.iter().chain(context_sections.iter()) {
        if section.stability == PromptStability::TurnScoped {
            first_turn_scoped.get_or_insert(section);
        } else if let Some(turn_section) = first_turn_scoped {
            return Some((turn_section, section));
        }
    }
    None
}

/// Returns `true` when `system_sections` followed by `context_sections` keeps
/// cacheability monotonic (no `Stable` or `AgentScoped` section after any
/// `TurnScoped` section).
pub fn is_stability_monotonic(
    system_sections: &[PromptSection],
    context_sections: &[PromptSection],
) -> bool {
    first_stability_monotonicity_violation(system_sections, context_sections).is_none()
}

/// Asserts cacheability monotonicity across
/// `system_sections.iter().chain(context_sections.iter())`: once `TurnScoped`
/// appears, no non-`TurnScoped` (`Stable` or `AgentScoped`) section may follow.
pub fn assert_stability_monotonic(
    system_sections: &[PromptSection],
    context_sections: &[PromptSection],
) {
    if let Some((turn_section, later_non_turn)) =
        first_stability_monotonicity_violation(system_sections, context_sections)
    {
        panic!(
            "prompt stability monotonicity violated: non-TurnScoped section `{}` ({:?}) appeared after TurnScoped section `{}`",
            later_non_turn.id, later_non_turn.stability, turn_section.id
        );
    }
}

pub fn section(name: &'static str, stability: PromptStability, content: String) -> PromptSection {
    PromptSection {
        name: name.to_string(),
        id: name.to_string(),
        content,
        stability,
        layout: PromptLayout::ScopedSuffix,
    }
}

/// Use only for fixed runtime contracts with no agent, workspace, or task inputs.
pub(crate) fn shared_section(
    name: &'static str,
    stability: PromptStability,
    content: String,
) -> PromptSection {
    PromptSection {
        layout: PromptLayout::SharedPrefix,
        ..section(name, stability, content)
    }
}

#[cfg(test)]
mod context_tests;
