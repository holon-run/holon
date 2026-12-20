//! Token budgeting, estimation, and section truncation helpers.

use holon_domain::token_estimate::{
    char_token_units, estimate_text_tokens as domain_estimate_text_tokens, text_token_units,
    tokens_to_max_units, units_to_tokens, TokenEstimateAccumulator,
};

use crate::PromptSection;

/// Estimate token count for a prompt section using the real rendered markdown
/// framing (`"## {name}\n{content}\n\n"`), with zero heap allocation.
pub fn estimate_section_tokens(section: &PromptSection) -> usize {
    let mut acc = TokenEstimateAccumulator::new();
    acc.push_str("## ");
    acc.push_str(&section.name);
    acc.push_char('\n');
    acc.push_str(&section.content);
    acc.push_str("\n\n");
    acc.finish()
}

/// Estimate token count for a text string using the shared character-category
/// weighted fixed-point estimator.
pub fn estimate_text_tokens(text: &str) -> usize {
    domain_estimate_text_tokens(text)
}

/// Truncate text to fit within a token budget, optionally appending a truncation
/// notice. Uses a single linear scan over Unicode scalar boundaries with no
/// intermediate allocations.
pub fn truncate_section_content(
    prefix: &str,
    text: &str,
    budget: usize,
    truncation_notice: Option<&str>,
) -> String {
    let prefix_units = text_token_units(prefix);
    let full_units = prefix_units.saturating_add(text_token_units(text));
    if units_to_tokens(full_units) <= budget {
        return format!("{prefix}{text}");
    }

    let suffix = format!("...{}", truncation_notice.unwrap_or(""));
    let fixed_units = prefix_units.saturating_add(text_token_units(&suffix));
    let max_units = tokens_to_max_units(budget);
    if fixed_units > max_units {
        return prefix.trim_end().to_string();
    }

    let remaining_units = max_units - fixed_units;
    let mut used_units = 0u64;
    let mut cut_byte = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        let next = used_units.saturating_add(char_token_units(ch));
        if next > remaining_units {
            break;
        }
        used_units = next;
        cut_byte = byte_idx + ch.len_utf8();
    }

    let mut out = String::with_capacity(prefix.len() + cut_byte + suffix.len());
    out.push_str(prefix);
    out.push_str(&text[..cut_byte]);
    out.push_str(&suffix);
    out
}

/// Fit a prompt section within a token budget, truncating content if necessary.
/// Returns `None` if the section cannot fit.
pub fn fit_section_to_budget(section: PromptSection, budget: usize) -> Option<PromptSection> {
    if budget == 0 {
        return None;
    }

    if estimate_section_tokens(&section) <= budget {
        return Some(section);
    }

    let mut header_acc = TokenEstimateAccumulator::new();
    header_acc.push_str("## ");
    header_acc.push_str(&section.name);
    header_acc.push_str("\n\n\n");
    let section_header_budget = header_acc.finish();
    if budget <= section_header_budget {
        return None;
    }

    let truncated_content = truncate_section_content(
        "",
        &section.content,
        budget.saturating_sub(section_header_budget),
        Some("\n[truncated for budget]"),
    );
    let fitted = PromptSection {
        content: truncated_content,
        ..section
    };
    if fitted.content.trim().is_empty() || estimate_section_tokens(&fitted) > budget {
        None
    } else {
        Some(fitted)
    }
}
