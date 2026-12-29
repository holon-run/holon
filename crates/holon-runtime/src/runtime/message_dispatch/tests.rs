use super::*;
use crate::types::{AuthorityClass, ToolExecutionRecord, ToolExecutionStatus};

#[test]
fn current_turn_tool_refs_use_turn_id_or_a_bounded_legacy_window() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default")?;
    let mut agent = AgentState::new("default");
    storage.write_agent_for_fixture(&agent)?;
    let created_at = Utc::now();
    let append = |id: &str, turn: Option<&str>, index, work: Option<&str>| {
        storage.append_tool_execution(&ToolExecutionRecord {
            id: id.into(),
            agent_id: "default".into(),
            work_item_id: work.map(str::to_owned),
            turn_index: index,
            turn_id: turn.map(str::to_owned),
            tool_name: "ApplyPatch".into(),
            created_at,
            completed_at: Some(created_at),
            duration_ms: 0,
            authority_class: AuthorityClass::OperatorInstruction,
            status: ToolExecutionStatus::Success,
            input: serde_json::json!(format!("--- /dev/null\n+++ b/{id}")),
            output: serde_json::json!({}),
            summary: "patch applied".into(),
            call_binding: None,
            invocation_surface: None,
        })
    };
    // Tied timestamps make evidence_id the ordering key. Only the first row
    // lies outside the legacy 64-row window.
    append("a", Some("current"), 1, Some("work"))?;
    for n in 0..61 {
        append(&format!("b{n}"), Some("other"), 2, None)?;
    }
    append("c", Some("current"), 1, Some("other-work"))?;
    append("d", Some("current"), 2, None)?;
    append("e", None, 1, Some("work"))?;

    let refs = |agent: &AgentState| -> Result<Vec<String>> {
        Ok(read_current_turn_tool_refs(&storage, agent, "work")?
            .into_iter()
            .map(|r| r.ref_id)
            .collect())
    };
    agent.current_turn_id = Some("current".into());
    assert_eq!(refs(&agent)?, ["a", "d"]);
    agent.current_turn_id = None;
    agent.turn_index = 0; // Legacy turn zero maps to index one.
    assert_eq!(refs(&agent)?, ["e"]);
    Ok(())
}
