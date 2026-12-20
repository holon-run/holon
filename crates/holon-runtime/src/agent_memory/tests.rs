use tempfile::tempdir;

use super::*;
use crate::types::LoadedAgentMemoryView;

fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
fn loads_missing_files_as_none() {
    let dir = tempdir().unwrap();
    let loaded = load_agent_memory_with_budget(dir.path(), 1500).unwrap();
    assert!(loaded.operator_source.is_none());
    assert!(loaded.self_source.is_none());
}

#[test]
fn loads_short_files_under_budget_without_truncation() {
    let dir = tempdir().unwrap();
    let memory = dir.path().join("memory");
    std::fs::create_dir_all(&memory).unwrap();
    write(
        &memory,
        "operator.md",
        "## Operator preferences\nUse English.\n",
    );
    write(
        &memory,
        "self.md",
        "## Self notes\nCross-workspace habit X.\n",
    );

    let loaded = load_agent_memory_with_budget(dir.path(), 1500).unwrap();

    let operator = loaded.operator_source.expect("operator source");
    assert!(!operator.truncated);
    assert_eq!(
        operator.total_chars,
        "## Operator preferences\nUse English.\n".chars().count()
    );
    assert_eq!(operator.content, "## Operator preferences\nUse English.\n");

    let self_md = loaded.self_source.expect("self source");
    assert!(!self_md.truncated);
    assert!(self_md.content.contains("Cross-workspace habit X."));
}

#[test]
fn truncates_long_files_at_budget_boundary() {
    let dir = tempdir().unwrap();
    let memory = dir.path().join("memory");
    std::fs::create_dir_all(&memory).unwrap();
    let body: String = "x".repeat(3000);
    write(&memory, "operator.md", &body);

    let loaded = load_agent_memory_with_budget(dir.path(), 100).unwrap();

    let operator = loaded.operator_source.expect("operator source");
    assert!(operator.truncated);
    assert_eq!(operator.total_chars, 3000);
    assert_eq!(operator.content.chars().count(), 100);
}

#[test]
fn treats_whitespace_only_files_as_empty() {
    let dir = tempdir().unwrap();
    let memory = dir.path().join("memory");
    std::fs::create_dir_all(&memory).unwrap();
    write(&memory, "operator.md", "   \n\t\n");

    let loaded = load_agent_memory_with_budget(dir.path(), 100).unwrap();

    let operator = loaded.operator_source.expect("operator source");
    assert!(!operator.truncated);
    assert_eq!(operator.total_chars, 0);
    assert_eq!(operator.content, "");
}

#[test]
fn view_drops_content_and_keeps_provenance() {
    let dir = tempdir().unwrap();
    let memory = dir.path().join("memory");
    std::fs::create_dir_all(&memory).unwrap();
    write(&memory, "operator.md", "operator body");
    write(&memory, "self.md", "self body");

    let loaded = load_agent_memory_with_budget(dir.path(), 1500).unwrap();
    let view: LoadedAgentMemoryView = (&loaded).into();

    assert_eq!(view.budget_chars, 1500);
    assert_eq!(
        view.operator_source.as_ref().map(|s| s.path.clone()),
        Some(memory.join("operator.md")),
    );
    assert_eq!(
        view.self_source.as_ref().map(|s| s.path.clone()),
        Some(memory.join("self.md")),
    );
}

#[test]
fn default_loader_uses_default_budget() {
    let dir = tempdir().unwrap();
    let memory = dir.path().join("memory");
    std::fs::create_dir_all(&memory).unwrap();
    let body: String = "a".repeat(DEFAULT_MEMORY_BUDGET_CHARS + 50);
    write(&memory, "operator.md", &body);

    let loaded = load_agent_memory(dir.path()).unwrap();

    assert_eq!(loaded.budget_chars, DEFAULT_MEMORY_BUDGET_CHARS);
    let operator = loaded.operator_source.expect("operator source");
    assert!(operator.truncated);
    assert_eq!(
        operator.content.chars().count(),
        DEFAULT_MEMORY_BUDGET_CHARS
    );
}
