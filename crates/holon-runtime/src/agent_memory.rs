use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::types::{AgentMemorySource, LoadedAgentMemory};

/// Default per-file character budget for the auto-loaded slice of
/// `agent_home/memory/{operator,self}.md`. Keeps the prompt injection bounded
/// while still letting a compact high-priority slice ride along with the
/// always-loaded guidance. Larger files remain available via
/// `MemorySearch` / `MemoryGet`.
pub const DEFAULT_MEMORY_BUDGET_CHARS: usize = 1500;

const OPERATOR_MEMORY_FILENAME: &str = "operator.md";
const SELF_MEMORY_FILENAME: &str = "self.md";

pub fn load_agent_memory(agent_home: &Path) -> Result<LoadedAgentMemory> {
    load_agent_memory_with_budget(agent_home, DEFAULT_MEMORY_BUDGET_CHARS)
}

pub fn load_agent_memory_with_budget(
    agent_home: &Path,
    budget_chars: usize,
) -> Result<LoadedAgentMemory> {
    let operator = load_source(
        agent_home.join("memory").join(OPERATOR_MEMORY_FILENAME),
        budget_chars,
    )?;
    let self_md = load_source(
        agent_home.join("memory").join(SELF_MEMORY_FILENAME),
        budget_chars,
    )?;
    Ok(LoadedAgentMemory {
        operator_source: operator,
        self_source: self_md,
        budget_chars,
    })
}

fn load_source(path: PathBuf, budget_chars: usize) -> Result<Option<AgentMemorySource>> {
    let raw = match crate::diagnostics::io_probe::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return Ok(Some(AgentMemorySource {
            path,
            content: String::new(),
            truncated: false,
            total_chars: 0,
        }));
    }
    let total_chars = trimmed.chars().count();
    let (content, truncated) = if total_chars <= budget_chars {
        (trimmed.to_string(), false)
    } else {
        let truncated_text: String = trimmed.chars().take(budget_chars).collect();
        (truncated_text, true)
    };
    Ok(Some(AgentMemorySource {
        path,
        content,
        truncated,
        total_chars,
    }))
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;
